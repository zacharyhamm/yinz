use super::{
    write::{replaced_value, NO_CHANGE, PERMANENT, SESSION},
    *,
};
use crate::configuration_drafts::{
    entries_at,
    tests::{binding, keymap, layers, leaf, location, node, refreshed, section, snapshot, written},
    Layer, Replacement,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use yinz_plugin_sdk::{
    palette::{Command, Context, Message, Reply, Scope},
    protocol,
    testing::{parent, Harness},
    types::{
        configuration::{ConfigurationSetting, Destination, Node, Patch},
        internal_ids::TerminalId,
        pane_id::PaneId,
    },
    Actor,
};

#[path = "configuration_palette/advanced.rs"]
mod advanced;
#[path = "configuration_palette/bindings.rs"]
mod bindings;
#[path = "configuration_palette/menu.rs"]
mod menu;
#[path = "configuration_palette/plugins.rs"]
mod plugins;
#[path = "configuration_palette/search.rs"]
mod search;
#[path = "configuration_palette/sections.rs"]
mod sections;
#[path = "configuration_palette/settings.rs"]
mod settings;
#[path = "configuration_palette/text.rs"]
mod text;
#[path = "configuration_palette/themes.rs"]
mod themes;

const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};

/// Drives one palette opening and plays the host.
///
/// [`Harness`] needs the reply to each command before the plugin sends it. This runs the
/// whole session again for each new command, so every run also repeats all earlier ones.
struct Editor {
    steps: Vec<Message>,
    script: Vec<(Value, Result<Value, String>)>,
    /// What the host holds. An accepted write replaces it.
    state: ConfigurationSnapshot,
    /// Answers the next preview in place of [`written`].
    preview: Option<ConfigurationSnapshot>,
    /// Refuse the next edits with these errors.
    refusals: VecDeque<String>,
    /// What the user's own files say. Forgetting a saved change brings it back.
    file: Vec<Node>,
    /// The clients' base before session changes, when it differs from disk.
    session_base: Option<Vec<Node>>,
    /// What a file after the one of these pages says. It decides these values.
    later: Vec<Patch>,
    /// How the host stores a node that it is given.
    respell: fn(&mut Node),
    /// Another client changes the configuration before each edit arrives.
    moving: bool,
    /// What the host says about an accepted edit.
    notice: String,
    previews: Vec<Edit>,
    writes: Vec<Edit>,
    /// The view on screen.
    view: Value,
    /// The open views below it, with their IDs and the text of their search.
    below: Vec<Open>,
    id: u64,
    next: u64,
    query: String,
    /// The rows of a list view. Nothing until the next look at a view that was refreshed.
    found: Vec<Value>,
    /// The last reply.
    reply: Value,
}

/// Keep the records of an edit as the host does. A new one takes the place of those that it covers,
/// and a reset stays only where another record is around it.
fn record(state: &mut ConfigurationSnapshot, edit: &Edit) {
    let written: Vec<_> = edit
        .patches
        .iter()
        .map(|patch| patch.path.clone())
        .collect();
    let touched = [&written[..], &edit.reset].concat();
    let covered = |path: &[String]| touched.iter().any(|new| path.starts_with(new));
    state.overrides.retain(|patch| !covered(&patch.path));
    for path in &touched {
        let mut records = state.overrides.iter();
        if records.any(|record| path.starts_with(&record.path)) {
            state.overrides.push(Patch {
                path: path.clone(),
                node: None,
                reset: true,
            });
        }
    }
    if edit.destination == Destination::Session {
        state.overrides.extend(edit.patches.clone());
        return;
    }
    state.managed.retain(|path| !covered(path));
    state.managed.extend(written);
}

struct Open {
    id: u64,
    view: Value,
    query: String,
}

impl Editor {
    /// Open the Configuration list.
    fn start(state: ConfigurationSnapshot) -> Self {
        Self::start_with_file(state, vec![])
    }

    fn start_with_file(state: ConfigurationSnapshot, file: Vec<Node>) -> Self {
        let mut editor = Self {
            steps: vec![],
            script: vec![],
            state,
            preview: None,
            refusals: VecDeque::new(),
            file,
            session_base: None,
            later: vec![],
            respell: |_| {},
            moving: false,
            notice: "Applied".into(),
            previews: vec![],
            writes: vec![],
            view: Value::Null,
            below: vec![],
            id: 0,
            next: 1,
            query: String::new(),
            found: vec![],
            reply: Value::Null,
        };
        let root = editor.discover(None, "");
        assert_eq!(root.len(), 1);
        assert_eq!(root[0]["id"], "configuration");
        assert_eq!(root[0]["label"], "Configuration…");
        assert_eq!(root[0]["aliases"], json!(ALIASES));
        editor.execute(&root[0]["handle"], None).unwrap();
        assert_eq!(editor.view["title"], "Configuration");
        editor
    }

    /// Open the Configuration list and choose a setting or section by its ID.
    fn open(state: ConfigurationSnapshot, id: &str) -> Self {
        Self::find(state, id, id)
    }

    /// Open the Configuration list, search it and choose a result.
    fn find(state: ConfigurationSnapshot, query: &str, id: &str) -> Self {
        let mut editor = Self::start(state);
        editor.search(query);
        editor.choose(id);
        editor
    }

    /// Open the advanced editor of a section.
    fn advanced(state: ConfigurationSnapshot, section: &str) -> Self {
        let mut editor = Self::open(state, section);
        editor.choose("advanced");
        editor
    }

    fn scope(&self) -> Scope {
        Scope {
            registration: "palette:1".into(),
            opening: 1,
            view: self.id,
            revision: self.steps.len() as u64 + 1,
        }
    }

    fn context(&self) -> Context {
        Context {
            client_id: 1,
            pane_id: PaneId::Terminal(TerminalId::new(4)),
            tab_id: 7,
            current_project: None,
            timezone: None,
            viewport: None,
        }
    }

    fn answer(&mut self, command: &Value) -> Result<Value, String> {
        if command == "GetConfigurationRevision" {
            return Ok(json!(self.state.revision));
        }
        let snapshot = |state: &ConfigurationSnapshot| Ok(json!(state));
        let Some(edit) = command.get("EditConfiguration") else {
            return match command.get("InspectConfiguration") {
                Some(theme) => snapshot(&with_theme(&self.state, theme.as_str())),
                None => Ok(Value::Null),
            };
        };
        let edit: Edit = serde_json::from_value(edit.clone()).unwrap();
        if self.moving {
            self.state.revision.push('~');
        }
        if let Some(refusal) = self.refusals.pop_front() {
            return Err(refusal);
        }
        if edit.revision != self.state.revision {
            return Err("Configuration changed. Reload before applying your draft.".into());
        }
        let mut result = written(&self.state, &self.uncovered(&edit));
        if edit.destination == Destination::Permanent {
            let later = Edit {
                patches: self.later.clone(),
                reset: vec![],
                ..edit.clone()
            };
            result = written(&result, &later);
        }
        // A running session does not take these.
        let kept = |node: &Node| !["env", "plugin_runners"].contains(&&*node.name);
        for (id, nodes) in &mut result.clients {
            nodes.retain(kept);
            let old = self.state.clients[id].iter();
            nodes.extend(old.filter(|node| !kept(node)).cloned());
        }
        record(&mut result, &edit);
        let nodes = result.clients.values_mut().chain([&mut result.saved]);
        nodes.flatten().for_each(self.respell);
        if edit.preview {
            let result = self.preview.take().unwrap_or(result);
            self.previews.push(edit);
            return snapshot(&with_theme(&result, None));
        }
        self.state = result;
        self.state.revision.push('+');
        self.state.notice.clone_from(&self.notice);
        self.writes.push(edit);
        snapshot(&with_theme(&self.state, None))
    }

    /// The edit with each reset as the value that lies below the edits of these pages.
    fn uncovered(&self, edit: &Edit) -> Edit {
        let below = match edit.destination {
            Destination::Session => self.session_base.as_ref().unwrap_or(&self.state.saved),
            Destination::Permanent => &self.file,
        };
        let mut edit = edit.clone();
        edit.reset.retain(|path| {
            let mut found = below.iter().flat_map(|node| entries_at(Some(node), path));
            let found = found.next().cloned();
            let missing = found.is_none();
            edit.patches.extend(found.map(|node| Patch {
                path: path.clone(),
                node: Some(node),
                reset: false,
            }));
            missing
        });
        edit
    }

    fn send(&mut self, message: Message) -> Result<Reply, String> {
        self.steps.push(message);
        loop {
            let mut harness = Harness::start(ConfigurationPalette, parent()).unwrap();
            for (command, reply) in &self.script {
                harness.expect_raw(command.clone(), reply.clone());
            }
            let mut complete = harness.load(CLIENT, BTreeMap::new(), false).is_ok();
            for step in &self.steps {
                complete = complete && harness.palette(CLIENT, step.clone()).is_ok();
            }
            if complete {
                harness.verify().unwrap();
                let last = harness.commands().last().unwrap().decoded.clone();
                let Some(PluginCommand::CommandPalette(Command::Reply { result, .. })) = last
                else {
                    panic!("no reply: {last:?}");
                };
                if let Ok(reply) = &result {
                    assert!(json!(reply).to_string().len() < 256 * 1024);
                }
                return result;
            }
            let commands = harness.commands();
            assert_eq!(
                commands.len(),
                self.script.len() + 1,
                "{:?}",
                harness.verify_script()
            );
            let command = commands.last().unwrap().call.command.clone();
            protocol::decode_command(command.clone()).unwrap();
            let reply = self.answer(&command);
            self.script.push((command, reply));
        }
    }

    fn discover(&mut self, source: Option<String>, query: &str) -> Vec<Value> {
        let message = Message::Discover {
            scope: self.scope(),
            context: self.context(),
            query: query.into(),
            source,
        };
        match self.send(message).unwrap() {
            Reply::Actions { actions } => actions.iter().map(|action| json!(action)).collect(),
            reply => panic!("{reply:?}"),
        }
    }

    /// Press Esc until `view` is on screen again.
    fn back(&mut self, view: &Value) {
        while self.view != *view {
            self.esc();
        }
        self.found.clear();
    }

    fn esc(&mut self) {
        let open = self.below.pop().expect("no view below");
        (self.id, self.view, self.query) = (open.id, open.view, open.query);
        self.found.clear();
    }

    fn push(&mut self, view: Value) {
        let below = Open {
            id: self.id,
            view: std::mem::replace(&mut self.view, view),
            query: std::mem::take(&mut self.query),
        };
        self.below.push(below);
        self.id = self.next;
        self.next += 1;
        self.found.clear();
    }

    fn search(&mut self, query: &str) -> Vec<String> {
        let source = self.view["source"].as_str().map(str::to_owned);
        assert!(source.is_some(), "{}", self.view);
        self.found = self.discover(source, query);
        self.query = query.into();
        self.ids()
    }

    fn ids(&self) -> Vec<String> {
        let ids = self.found.iter().map(|action| action["id"].as_str());
        ids.map(|id| id.unwrap().to_owned()).collect()
    }

    /// The rows on screen. The host asks for them again after a view returns.
    fn look(&mut self) -> Vec<String> {
        if self.found.is_empty() {
            let query = self.query.clone();
            self.search(&query);
        }
        self.ids()
    }

    /// The text of each cell of the rows with cells.
    fn table(&mut self) -> Vec<Vec<String>> {
        self.look();
        let rows = self.found.iter().filter_map(|row| row["cells"].as_array());
        let text = |cell: &Value| cell.as_str().unwrap().to_owned();
        rows.map(|cells| cells.iter().map(text).collect()).collect()
    }

    fn label(&mut self, id: &str) -> String {
        self.look();
        let row = self.found.iter().find(|row| row["id"] == id);
        let row = row.unwrap_or_else(|| panic!("no {id} in {:?}", self.ids()));
        row["label"].as_str().unwrap().replace('\\', "")
    }

    fn execute(&mut self, handle: &Value, values: Option<Value>) -> Result<(), String> {
        let message = Message::Execute {
            scope: self.scope(),
            context: self.context(),
            handle: handle.as_str().unwrap().into(),
            values: values.map(|values| serde_json::from_value(values).unwrap()),
        };
        let reply = json!(self.send(message)?);
        match reply["type"].as_str() {
            Some("view") => self.push(reply["view"].clone()),
            Some("return") => {
                while self.id != reply["to"] {
                    self.esc();
                }
                self.found.clear();
                if reply["view"].is_object() {
                    self.push(reply["view"].clone());
                }
            },
            _ => {},
        }
        self.reply = reply;
        Ok(())
    }

    fn handle(&mut self, id: &str) -> Value {
        if self.view["type"] == "actions" {
            self.look();
        }
        let actions = match self.view["type"].as_str() {
            Some("actions") => &self.found,
            _ => self.view["actions"].as_array().unwrap(),
        };
        let found = actions.iter().find(|action| action["id"] == id);
        let missing = || panic!("no {id} in {} {:?}", self.view, self.ids());
        found.unwrap_or_else(missing)["handle"].clone()
    }

    /// Whether the page offers this row or button.
    fn offers(&mut self, id: &str) -> bool {
        if self.view["type"] == "actions" {
            return self.look().iter().any(|found| found == id);
        }
        let actions = self.view["actions"].as_array().unwrap();
        actions.iter().any(|action| action["id"] == id)
    }

    /// The question on screen, as the user reads it.
    fn question(&self) -> String {
        assert_eq!(self.view["confirmation"], true, "{}", self.view);
        self.title()
    }

    fn title(&self) -> String {
        self.view["title"].as_str().unwrap().replace('\\', "")
    }

    fn choose(&mut self, id: &str) {
        let handle = self.handle(id);
        self.execute(&handle, None).unwrap();
    }

    fn choose_all(&mut self, ids: &[&str]) {
        for id in ids {
            self.choose(id);
        }
    }

    /// Use a form's action after typing `values`.
    fn act(&mut self, id: &str, values: Value) {
        let handle = self.handle(id);
        self.execute(&handle, Some(values)).unwrap();
    }

    fn try_submit(&mut self, values: Value) -> Result<(), String> {
        let handle = self.view["handle"].clone();
        let edits = |editor: &Self| {
            let commands = editor.script.iter().map(|(command, _)| command);
            let edits = commands.filter(|command| command.get("EditConfiguration").is_some());
            edits.count()
        };
        let before = edits(self);
        let result = self.execute(&handle, Some(values));
        // The palette goes to the field that a message starts with. The host names no fields.
        if let Err(error) = &result
            && edits(self) == before
            && let Some(fields @ [_, _, ..]) = self.view["fields"].as_array().map(Vec::as_slice)
        {
            let mut labels = fields.iter().map(|field| field["label"].as_str().unwrap());
            assert!(labels.any(|label| error.starts_with(label)), "{error}");
        }
        result
    }

    fn submit(&mut self, values: Value) {
        self.try_submit(values).unwrap();
    }

    /// Approve the confirmation on screen.
    fn approve(&mut self) {
        assert_eq!(self.view["confirmation"], true, "{}", self.view);
        assert_eq!(self.view["fields"], json!([]));
        self.submit(json!({}));
    }

    /// Press one of the two buttons that write the form.
    fn try_write(&mut self, button: &str, values: Value) -> Result<(), String> {
        if self.view["submitLabel"] == button {
            return self.try_submit(values);
        }
        assert_eq!(button, PERMANENT, "{}", self.view);
        let actions = self.view["actions"].as_array().unwrap();
        let save = actions.iter().find(|action| action["id"] == "save");
        let save = save.unwrap_or_else(|| panic!("no save in {}", self.view));
        assert_eq!(save["label"], PERMANENT);
        self.execute(&save["handle"].clone(), Some(values))
    }

    fn write(&mut self, button: &str, values: Value) {
        self.try_write(button, values).unwrap();
    }

    fn apply(&mut self, button: &str) {
        self.write(button, json!({}));
    }

    /// The message of a page that went back to its list.
    fn returned(&self) -> &str {
        assert_eq!(self.reply["type"], "return", "{}", self.view);
        self.reply["notification"].as_str().unwrap()
    }

    /// The same, as the user reads it.
    fn notice(&self) -> String {
        self.returned().replace('\\', "")
    }

    fn written(&self) -> &Edit {
        assert_ne!(self.returned(), NO_CHANGE);
        assert_eq!(self.writes.len(), 1);
        &self.writes[0]
    }

    fn unchanged(&self) {
        assert_eq!(self.returned(), NO_CHANGE);
        assert!(self.writes.is_empty());
    }

    /// The description as the user reads it.
    fn description(&self) -> String {
        let text = self.view["description"].as_str().unwrap_or_default();
        text.replace("&#10;", "\n").replace('\\', "")
    }

    fn field(&self, id: &str) -> &Value {
        let fields = self.view["fields"].as_array().unwrap();
        let found = fields.iter().find(|field| field["id"] == id);
        found.unwrap_or_else(|| panic!("no field {id} in {}", self.view))
    }

    /// The first cell of each entry in the advanced editor.
    fn entries(&mut self) -> Vec<String> {
        self.look();
        let entries = self.found.iter();
        let entries = entries.filter(|row| row["id"].as_str().unwrap().starts_with("entry:"));
        let text = |row: &Value| row["cells"][0].as_str().unwrap().to_owned();
        entries.map(text).collect()
    }
}

/// An inspection has the colors of at most one theme.
fn with_theme(state: &ConfigurationSnapshot, theme: Option<&str>) -> ConfigurationSnapshot {
    let mut state = state.clone();
    let nodes = state
        .clients
        .values_mut()
        .chain([&mut state.saved])
        .flatten();
    let themes = nodes.filter(|node| node.name == "themes");
    let others = themes.flat_map(|themes| &mut themes.children);
    let others = others.filter(|node| Some(node.name.as_str()) != theme);
    others.for_each(|theme| theme.children.clear());
    state
}

fn mouse(value: Value) -> Node {
    node("mouse_mode", vec![value], vec![])
}

fn setting(name: &str) -> ConfigurationSetting {
    ConfigurationSetting {
        name: name.into(),
        label: name.replace('_', " "),
        kind: "boolean".into(),
        choices: vec!["Enabled".into(), "Disabled".into()],
        minimum: None,
        maximum: None,
        help: "Mouse".into(),
        timing: "Applies to this session".into(),
        path: vec![],
        default: String::new(),
        category: String::new(),
        range: None,
    }
}

/// `mouse_mode` as client 1, client 2 and the file hold it.
fn settings(first: bool, second: bool, saved: bool) -> ConfigurationSnapshot {
    let mut state = layers(
        mouse(json!(first)),
        mouse(json!(second)),
        mouse(json!(saved)),
    );
    state.sections.clear();
    state.catalog = vec![setting("mouse_mode")];
    state
}

fn valued(kind: &str, value: Value, choices: &[&str]) -> ConfigurationSnapshot {
    let mut state = settings(true, true, true);
    state.catalog[0].kind = kind.into();
    state.catalog[0].choices = choices.iter().map(|choice| (*choice).into()).collect();
    state.saved = vec![mouse(value.clone())];
    for client in state.clients.values_mut() {
        *client = vec![mouse(value.clone())];
    }
    state
}

fn set(path: &[&str], node: Option<Node>) -> Patch {
    Patch {
        path: path.iter().map(|part| (*part).into()).collect(),
        node,
        reset: false,
    }
}
