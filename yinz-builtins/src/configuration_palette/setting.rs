//! The page of one setting.

use super::{
    action,
    format::{can_show, clip_marked, display},
    inspect, message, root_id, show, text, themes,
    write::{write_form, Prepare, Write},
};
use crate::{
    configuration_drafts::{
        theme_names, value_text, Draft, Inspection, Origin, State, FRAME_STYLE, PANE_FRAMES,
    },
    session_palette::single_line,
};
use serde_json::Value;
use std::rc::Rc;
use yinz_plugin_sdk::{
    palette::{self, choice, escape_literal, Field, Form, Input, Values},
    types::configuration::{ConfigurationSetting, ConfigurationSnapshot, Destination, Node},
    Error, Host,
};

/// A longer value is cut where the page or a message only mentions it.
const MENTION_CHARS: usize = 60;
/// Ranges reach this where nothing but the size of the stored number limits them.
const UNLIMITED: f64 = i32::MAX as f64;

/// What no text means in a text setting where it is a value of its own. In others it means the
/// default.
#[derive(Clone, Copy)]
struct NoText {
    setting: &'static str,
    /// What lists and messages show for it.
    value: &'static str,
    /// The button that sets it.
    button: &'static str,
    help: &'static str,
}

const NO_TEXTS: [NoText; 2] = [
    NoText {
        setting: "word_separators",
        value: "No characters",
        button: "Use no characters…",
        help: "Leave empty for no characters.",
    },
    NoText {
        setting: "terminal.title_font",
        value: "The window's font",
        button: "Use the window's font…",
        help: "Leave empty for the window's font.",
    },
];

impl NoText {
    fn of(setting: &ConfigurationSetting) -> Option<Self> {
        let mut all = NO_TEXTS.into_iter();
        all.find(|empty| empty.setting == setting.name)
    }
}

/// How a form shows and reads one setting.
enum Control {
    /// The first option stands for the default.
    Choice(Vec<String>),
    /// The input kind of a text field, where no text stands for the default.
    Text(&'static str),
    /// A text field where no text is a value.
    Any(NoText),
}

impl Control {
    fn new(setting: &ConfigurationSetting, snapshot: &ConfigurationSnapshot, client: &str) -> Self {
        let choices = match setting.kind.as_str() {
            "boolean" => vec!["Enabled".into(), "Disabled".into()],
            "theme" => theme_names(snapshot, client),
            "choice" => setting.choices.clone(),
            _ => vec![],
        };
        if !choices.is_empty() {
            return Self::Choice(choices);
        }
        if let Some(empty) = NoText::of(setting) {
            return Self::Any(empty);
        }
        Self::Text(match setting.kind.as_str() {
            "list" | "mapping" | "multiline" => "multiline",
            "file" => "file",
            "directory" => "directory",
            _ => "text",
        })
    }

    /// The value that submitted text stands for, or `None` for the default.
    fn read(&self, setting: &ConfigurationSetting, text: &str) -> Option<String> {
        let number = matches!(
            setting.kind.as_str(),
            "number" | "integer" | "decimal" | "depth"
        );
        let text = if number { text.trim() } else { text };
        let unset = match self {
            Self::Choice(_) => text == default_option(setting),
            Self::Text(_) => text.trim().is_empty(),
            Self::Any(_) => false,
        };
        (!unset).then(|| text.to_owned())
    }
}

/// What applies without a configured value.
pub(super) fn default_text(setting: &ConfigurationSetting) -> String {
    if setting.default.is_empty() {
        "Default".into()
    } else {
        setting.default.clone()
    }
}

/// Each of the two settings for pane frames can turn frames off, and is then the default of the
/// other one.
const FRAMES: [(&str, &str, &str); 2] = [
    (
        PANE_FRAMES,
        "Disabled",
        "The default is Disabled while Frame style is none.",
    ),
    (
        FRAME_STYLE,
        "none",
        "The default is none while Pane frames is Disabled.",
    ),
];

/// The setting with the default that applies in this inspection, which the lists show too.
fn with_default(
    setting: &ConfigurationSetting,
    snapshot: &ConfigurationSnapshot,
    client: &str,
) -> ConfigurationSetting {
    let mut setting = setting.clone();
    if let Some(at) = FRAMES.iter().position(|(name, ..)| *name == setting.name)
        && Inspection::new(snapshot, client).turns_frames_off(FRAMES[1 - at].0)
    {
        let (_, default, why) = FRAMES[at];
        setting.default = default.into();
        setting.help = format!("{}\n{why}", setting.help);
    }
    setting
}

/// A configured value for lists and messages.
pub(super) fn shown(setting: &ConfigurationSetting, node: &Node) -> String {
    match NoText::of(setting) {
        Some(empty) if field_text(setting, node).is_empty() => empty.value.into(),
        _ => value_text(&setting.kind, node),
    }
}

/// The configuration file that ships with Yinz sets some values that are the defaults.
pub(super) fn repeats_default(setting: &ConfigurationSetting, state: &State<'_>) -> bool {
    state.origin == Origin::Saved && !state.managed && state.text(setting) == setting.default
}

fn default_option(setting: &ConfigurationSetting) -> String {
    match setting.default.as_str() {
        "" => "Default".into(),
        "Not set" => "Not set".into(),
        default => format!("Default ({default})"),
    }
}

/// A configured value as the text of its field.
fn field_text(setting: &ConfigurationSetting, node: &Node) -> String {
    let texts = |separator| {
        let texts = node.arguments.iter().map(|value| match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        });
        texts.collect::<Vec<_>>().join(separator)
    };
    match setting.kind.as_str() {
        "mapping" => node
            .children
            .iter()
            .map(|entry| match entry.arguments.first() {
                Some(Value::String(text))
                    if text.trim() == text
                        && !text.starts_with('"')
                        && !text.contains(char::is_control) =>
                {
                    format!("{}={text}", entry.name)
                },
                Some(quoted) => format!("{}={quoted}", entry.name),
                None => format!("{}=", entry.name),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        "list" => texts("\n"),
        "text" | "multiline" | "file" | "directory" => texts(" "),
        // A file can hold a percentage.
        "number" => texts(" ").trim_end_matches('%').to_owned(),
        kind => value_text(kind, node),
    }
}

/// `to` is the list that a finished write goes back to.
pub(super) fn setting_form(draft: &Draft, client: &str, to: u64) -> Result<Form, Error> {
    let known = draft.setting();
    let known = known.ok_or_else(|| message("Select a catalog setting"))?;
    let snapshot = draft.snapshot();
    let setting = with_default(known, snapshot, client);
    let state = Inspection::new(snapshot, client).setting(&setting);
    let control = Control::new(&setting, snapshot, client);
    let current = state.configured.map(|node| field_text(&setting, node));
    let (field, initial) = field(&setting, &control, current.as_deref())?;
    let change = Rc::new(Change {
        draft: draft.clone(),
        setting: known.clone(),
        client: client.to_owned(),
        to,
    });
    let buttons = change.buttons(&state, &control)?;
    let hidden = current.as_deref().is_some_and(|text| !can_show(text));
    let explained = description(&setting, &state, hidden);
    let label = setting.label.clone();
    let prepare: Prepare = Rc::new(move |host, values: &Values, destination| {
        let text = values.get("value").map_or("", String::as_str);
        let wanted = if text == initial {
            // The field cannot show this value, so this is not a wish to replace it.
            if hidden {
                return Ok(None);
            }
            current.clone()
        } else {
            control.read(&setting, text)
        };
        change.write(host, wanted, destination)
    });
    let permanent_only = draft.permanent_only();
    let mut form = write_form(&label, vec![field], permanent_only, to, prepare);
    form.description = explained;
    form.actions.extend(buttons);
    Ok(form)
}

/// The explanation, then the facts that apply: the values by layer and when a change counts.
fn description(setting: &ConfigurationSetting, state: &State<'_>, hidden: bool) -> String {
    let mut lines = vec![setting.help.clone()];
    if setting.kind == "theme" {
        lines.push("“Change theme…” in the command palette shows each theme as you pick.".into());
    }
    let mention = |text: &str| clip_marked(&single_line(text), MENTION_CHARS);
    let value = |node: &Node| mention(&shown(setting, node));
    let mut facts = vec![];
    // An unset choice names the default in its field.
    let choice = matches!(setting.kind.as_str(), "boolean" | "choice" | "theme");
    if !setting.default.is_empty() && !(choice && state.configured.is_none()) {
        facts.push(format!("Default: {}", mention(&setting.default)));
    }
    if let Some(saved) = state.saved.filter(|_| !repeats_default(setting, state)) {
        facts.push(format!("Saved: {}", value(saved)));
    }
    if state.origin == Origin::Session {
        let session = state.configured.map_or_else(|| "Default".into(), value);
        facts.push(format!("This session: {session}"));
    }
    if !facts.is_empty() {
        lines.push(facts.join(" · "));
    }
    if hidden {
        lines.push("The current value has characters that this page cannot show.".into());
    }
    if let Some(applies) = text::applies(&setting.timing) {
        lines.push(format!("{applies}."));
    }
    lines.retain(|line| !line.is_empty());
    escape_literal(&lines.join("\n"))
}

/// The field and the text it opens with.
fn field(
    setting: &ConfigurationSetting,
    control: &Control,
    current: Option<&str>,
) -> Result<(Field, String), Error> {
    if let Control::Choice(choices) = control {
        let default = default_option(setting);
        let mut options = vec![default.clone()];
        // A configuration can hold a value that the catalog does not offer.
        let other = current.filter(|current| !choices.iter().any(|choice| choice == current));
        options.extend(other.map(str::to_owned));
        // The first step from an unset value must change something, so what already applies
        // comes last.
        let (same, others): (Vec<_>, _) = choices
            .iter()
            .cloned()
            .partition(|choice| current.is_none() && *choice == setting.default);
        options.extend(others.into_iter().chain(same));
        options.retain(|option| !option.trim().is_empty() && !option.contains(char::is_control));
        let initial = current.unwrap_or(&default).to_owned();
        let initial = if options.contains(&initial) {
            initial
        } else {
            default
        };
        let field = choice("value", "Value", options, Some(initial.clone()));
        return Ok((field.map_err(Error::Message)?, initial));
    }
    let initial = current.filter(|text| can_show(text)).unwrap_or_default();
    let (kind, empty) = match control {
        Control::Text(kind) => (*kind, "Leave empty for the default."),
        Control::Any(empty) if current.is_some() => ("text", empty.help),
        _ => ("text", "Leave empty to keep the default."),
    };
    let help = [limits(setting), empty.into()];
    let help: Vec<_> = help.into_iter().filter(|text| !text.is_empty()).collect();
    let input = Input {
        initial_value: initial.into(),
        help: Some(help.join(" ")),
        ..Default::default()
    };
    // The number input refuses an empty field, so the draft checks numbers.
    let field = match kind {
        "file" => palette::file,
        "directory" => palette::directory,
        "text" if !initial.contains(['\n', '\t']) => palette::text,
        _ => palette::multiline,
    };
    let field = field("value", "Value", input).map_err(Error::Message)?;
    Ok((field, initial.into()))
}

/// What the field accepts, such as `From 3 to 384.`
fn limits(setting: &ConfigurationSetting) -> String {
    let bound = |limit: Option<u64>| limit.map(|limit| limit as f64);
    let (low, high) = match setting.range {
        Some([low, high]) => (Some(low), Some(high)),
        None => (bound(setting.minimum), bound(setting.maximum)),
    };
    let range = match (low, high.filter(|high| *high < UNLIMITED)) {
        (Some(low), Some(high)) => format!("from {low} to {high}"),
        (Some(low), None) => format!("{low} or more"),
        (None, Some(high)) => format!("{high} or less"),
        (None, None) => String::new(),
    };
    match setting.kind.as_str() {
        "number" | "integer" if range.is_empty() => "A whole number.".into(),
        "number" | "integer" => format!("A whole number, {range}."),
        "decimal" => format!("A number, {range}."),
        "depth" => format!("Enabled, Disabled or a whole number {range}."),
        "list" | "mapping" => "One entry on each line.".into(),
        _ => String::new(),
    }
}

/// Makes the writes of one setting page.
struct Change {
    draft: Draft,
    setting: ConfigurationSetting,
    client: String,
    to: u64,
}

impl Change {
    /// Set the value or, with `None`, use the default. Returns nothing if that is so already.
    fn write(
        &self,
        host: &mut Host<'_>,
        wanted: Option<String>,
        destination: Destination,
    ) -> Result<Option<Write>, Error> {
        let mut fresh = None;
        if self.holds(self.draft.snapshot(), wanted.as_deref(), &destination) {
            // The page can be older than another client's change to this setting.
            let now = inspect(host)?;
            if self.holds(&now, wanted.as_deref(), &destination) {
                return Ok(None);
            }
            fresh = Some(now);
        }
        let mut draft = self.draft.clone();
        match &wanted {
            Some(text) => draft.set_scalar(text),
            None => draft.unset(),
        }
        .map_err(message)?;
        if let Some(fresh) = fresh {
            draft = draft.rebase(fresh).map_err(message)?;
        }
        let theme = self.unsaved_theme(draft.snapshot(), wanted.as_deref(), &destination);
        let theme = theme.map(str::to_owned);
        let mut write = self.prepared(draft, destination);
        if let Some(theme) = theme {
            let (client, name) = (self.client.clone(), theme.clone());
            write.also =
                Rc::new(move |host, snapshot| themes::unsaved(host, snapshot, &client, &name));
            let client = self.client.clone();
            write.more = Rc::new(move |written| {
                let saved = !themes::only_in_session(written, &client, &theme);
                saved.then(|| format!("The theme {theme} is saved too"))
            });
        }
        Ok(Some(write))
    }

    /// A theme that only the session has. The next one would not find it by its saved name.
    fn unsaved_theme<'a>(
        &self,
        snapshot: &ConfigurationSnapshot,
        wanted: Option<&'a str>,
        destination: &Destination,
    ) -> Option<&'a str> {
        let saves = self.setting.kind == "theme" && *destination == Destination::Permanent;
        let theme = wanted.filter(|_| saves)?;
        themes::only_in_session(snapshot, &self.client, theme).then_some(theme)
    }

    /// Whether every place that the write reaches holds this value already. The host fills in
    /// defaults, so only a configured value counts as one.
    fn holds(
        &self,
        snapshot: &ConfigurationSnapshot,
        wanted: Option<&str>,
        destination: &Destination,
    ) -> bool {
        let is_wanted = |node: Option<&Node>| {
            node.map(|node| field_text(&self.setting, node)).as_deref() == wanted
        };
        let clients = snapshot.clients.keys().map(String::as_str);
        let sessions = std::iter::once(self.client.as_str())
            .chain(clients)
            .all(|client| {
                let state = Inspection::new(snapshot, client).setting(&self.setting);
                is_wanted(state.configured)
            });
        let own = Inspection::new(snapshot, &self.client).setting(&self.setting);
        match destination {
            Destination::Session => sessions,
            Destination::Permanent => {
                let theme = self.unsaved_theme(snapshot, wanted, destination);
                sessions && is_wanted(own.saved) && !own.overridden && theme.is_none()
            },
        }
    }

    fn prepared(&self, draft: Draft, destination: Destination) -> Write {
        let (setting, client) = (self.setting.clone(), self.client.clone());
        // Say what applies now. That can differ from what the user typed.
        let changed = move |written: &ConfigurationSnapshot| {
            let state = Inspection::new(written, &client).setting(&setting);
            let setting = with_default(&setting, written, &client);
            let value = match state.configured {
                Some(node) => shown(&setting, node),
                None if ["", "Not set"].contains(&setting.default.as_str()) => state.text(&setting),
                None => format!("{}, the default", setting.default),
            };
            let value = clip_marked(&single_line(&value), MENTION_CHARS);
            format!("{}: {value}", setting.label)
        };
        Write::new(draft, destination, self.to, Rc::new(changed))
    }

    /// The buttons beside those that apply the field.
    fn buttons(
        self: &Rc<Self>,
        state: &State<'_>,
        control: &Control,
    ) -> Result<Vec<palette::Choice>, Error> {
        let root = root_id(&self.draft)?;
        let mut buttons = vec![];
        let mut reset = |id: &str, label: &str, destination: Destination, place: &'static str| {
            let change = self.clone();
            buttons.push(action(id, label, move |host, _| {
                let draft = change.draft.reset_only(root).map_err(message)?;
                let mut write = change.prepared(draft, destination.clone());
                write.place = place;
                // Only the host knows the value below this one, so it decides. The page says why
                // in its own words.
                write
                    .run(host, None)
                    .map_err(|error| change.draft.check_unset().map_or_else(message, |()| error))
            }));
        };
        if state.overridden && !self.setting.permanent_only() {
            reset(
                "undo",
                "Undo session change",
                Destination::Session,
                "session change undone",
            );
        }
        if state.managed {
            reset(
                "forget",
                "Forget saved change",
                Destination::Permanent,
                "saved change forgotten",
            );
        }
        // An empty field stands for the default or for no text. The other needs a button.
        let field = !matches!(control, Control::Choice(_));
        match (state.configured, control) {
            (None, Control::Any(empty)) => {
                buttons.push(self.button("empty", empty.button, Some(String::new())));
            },
            (Some(node), _)
                if matches!(control, Control::Any(_))
                    || field && field_text(&self.setting, node).is_empty() =>
            {
                buttons.push(self.button("default", "Use default…", None));
            },
            _ => {},
        }
        Ok(buttons)
    }

    /// Opens a page that applies one value to the session or saves it.
    fn button(
        self: &Rc<Self>,
        id: &str,
        label: &'static str,
        wanted: Option<String>,
    ) -> palette::Choice {
        let change = self.clone();
        action(id, label, move |_, _| {
            let (written, wanted) = (change.clone(), wanted.clone());
            let prepare: Prepare = Rc::new(move |host, _, destination| {
                written.write(host, wanted.clone(), destination)
            });
            let title = format!(
                "{}: {}",
                change.setting.label,
                label.trim_end_matches('…').to_lowercase()
            );
            let permanent_only = change.setting.permanent_only();
            let mut form = write_form(&title, vec![], permanent_only, change.to, prepare);
            form.description = format!("Default: {}", display(&default_text(&change.setting)));
            show(form)
        })
    }
}
