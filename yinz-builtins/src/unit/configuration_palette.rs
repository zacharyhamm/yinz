use super::*;
use crate::configuration_drafts::tests::{
    binding, keymap, layers, leaf, location, node, refreshed, section, snapshot, written,
};
use std::collections::VecDeque;
use yinz_plugin_sdk::{
    palette::{Command, Context, Message, Reply, Scope},
    protocol,
    testing::{parent, Harness},
    types::{configuration::Patch, internal_ids::TerminalId, pane_id::PaneId},
    Actor,
};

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
    /// How the host stores a node that it is given.
    respell: fn(&mut Node),
    previews: Vec<Edit>,
    writes: Vec<Edit>,
    /// The view on screen, or the final reply.
    view: Value,
    /// The entries of a list view.
    found: Vec<Value>,
}

impl Editor {
    /// Open the Configuration list.
    fn start(state: ConfigurationSnapshot) -> Self {
        let mut editor = Self {
            steps: vec![],
            script: vec![],
            state,
            preview: None,
            refusals: VecDeque::new(),
            respell: |_| {},
            previews: vec![],
            writes: vec![],
            view: Value::Null,
            found: vec![],
        };
        let root = editor.discover(None, "");
        assert_eq!(root.len(), 1);
        assert_eq!(root[0]["id"], "configuration");
        assert_eq!(root[0]["label"], "Configuration…");
        assert_eq!(root[0]["aliases"], json!(["settings"]));
        editor.execute(&root[0]["handle"], None).unwrap();
        assert_eq!(editor.view["title"], "Configuration");
        editor
    }

    /// Open the Configuration list and choose an entry.
    fn open(state: ConfigurationSnapshot, id: &str) -> Self {
        let mut editor = Self::start(state);
        editor.choose(id);
        editor
    }

    fn scope(&self) -> Scope {
        Scope {
            registration: "palette:1".into(),
            opening: 1,
            view: 1,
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
        let snapshot = |state: &ConfigurationSnapshot| Ok(json!(state));
        let Some(edit) = command.get("EditConfiguration") else {
            return match command.get("InspectConfiguration") {
                Some(_) => snapshot(&self.state),
                None => Ok(Value::Null),
            };
        };
        let edit: Edit = serde_json::from_value(edit.clone()).unwrap();
        if let Some(refusal) = self.refusals.pop_front() {
            return Err(refusal);
        }
        if edit.revision != self.state.revision {
            return Err("Configuration changed. Reload before applying your draft.".into());
        }
        let mut result = written(&self.state, &edit);
        let nodes = result.clients.values_mut().chain([&mut result.saved]);
        nodes.flatten().for_each(self.respell);
        if edit.preview {
            let result = self.preview.take().unwrap_or(result);
            self.previews.push(edit);
            return snapshot(&result);
        }
        self.state = result;
        self.state.revision.push('+');
        self.state.notice = "Applied".into();
        self.writes.push(edit);
        snapshot(&self.state)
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

    /// Press Esc until `view` is on screen again. A form keeps what was typed, so pass that
    /// again to submit it.
    fn back(&mut self, view: &Value) {
        self.view = view.clone();
        self.found.clear();
    }

    fn search(&mut self, query: &str) -> Vec<String> {
        let source = self.view["source"].as_str().map(str::to_owned);
        assert!(source.is_some(), "{}", self.view);
        self.found = self.discover(source, query);
        let found = self.found.iter();
        found
            .map(|action| action["id"].as_str().unwrap().to_owned())
            .collect()
    }

    fn execute(&mut self, handle: &Value, values: Option<Value>) -> Result<(), String> {
        let message = Message::Execute {
            scope: self.scope(),
            context: self.context(),
            handle: handle.as_str().unwrap().into(),
            values: values.map(|values| serde_json::from_value(values).unwrap()),
        };
        let reply = json!(self.send(message)?);
        self.view = match reply.get("view") {
            Some(view) if reply["type"] == "view" => view.clone(),
            _ => reply,
        };
        self.found.clear();
        Ok(())
    }

    fn handle(&mut self, id: &str) -> Value {
        if self.view["type"] == "actions" && self.found.is_empty() {
            self.search("");
        }
        let actions = match self.view["type"].as_str() {
            Some("actions") => &self.found,
            _ => self.view["actions"].as_array().unwrap(),
        };
        let found = actions.iter().find(|action| action["id"] == id);
        found.unwrap_or_else(|| panic!("no {id} in {}", self.view))["handle"].clone()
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
        self.execute(&handle, Some(values))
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

    fn apply(&mut self, destination: &str) {
        self.submit(json!({"destination": destination}));
    }

    fn written(&self) -> &Edit {
        assert_eq!(self.view["type"], "complete", "{}", self.view);
        assert_eq!(self.view["notification"], "Applied");
        assert_eq!(self.writes.len(), 1);
        &self.writes[0]
    }

    fn field(&self, id: &str) -> &Value {
        let fields = self.view["fields"].as_array().unwrap();
        let found = fields.iter().find(|field| field["id"] == id);
        found.unwrap_or_else(|| panic!("no field {id} in {}", self.view))
    }

    fn entries(&mut self) -> Vec<String> {
        self.search("");
        let found = self.found.iter();
        found
            .filter(|action| action["id"].as_str().unwrap().starts_with("entry:"))
            .map(|action| action["label"].as_str().unwrap().to_owned())
            .collect()
    }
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

#[test]
fn settings_submit_their_value_and_destination_together() {
    for (label, destination) in [
        (SESSION, Destination::Session),
        (PERMANENT, Destination::Permanent),
    ] {
        let mut editor = Editor::open(settings(true, true, true), "mouse_mode");
        assert_eq!(editor.view["title"], "mouse mode");
        assert_eq!(editor.view["description"], "Mouse");
        assert_eq!(editor.view["submitLabel"], "Apply change");
        assert_eq!(editor.field("value")["initialValue"], "Enabled");
        assert_eq!(
            editor.field("value")["options"],
            json!(["Enabled", "Disabled"])
        );
        assert_eq!(
            editor.field("destination")["options"],
            json!([SESSION, PERMANENT])
        );
        assert_eq!(editor.field("destination")["initialValue"], SESSION);
        // An unrelated change does not move the draft to another revision.
        assert!(editor.writes.is_empty() && editor.previews.is_empty());
        editor.submit(json!({"value": "Disabled", "destination": label}));
        let edit = editor.written().clone();
        assert_eq!(
            edit,
            Edit {
                revision: "opening-revision".into(),
                destination,
                patches: vec![set(&["mouse_mode"], Some(mouse(json!(false))))],
                reset: vec![],
                preview: false,
            }
        );
        assert!(json!(edit).get("preview").is_none());
        // Only a permanent write asks the host for its result first.
        let previewed = label == PERMANENT;
        assert_eq!(editor.previews.len(), usize::from(previewed));
        for preview in &editor.previews {
            assert!(preview.preview);
            assert_eq!(preview.patches, edit.patches);
        }
    }
}

#[test]
fn startup_settings_can_only_be_saved_permanently() {
    for timing in ["On next session start", "On next client start"] {
        let mut state = settings(true, true, true);
        state.catalog[0].timing = timing.into();
        let mut editor = Editor::open(state, "mouse_mode");
        assert_eq!(editor.field("destination")["options"], json!([PERMANENT]));
        assert_eq!(editor.field("destination")["initialValue"], PERMANENT);
        editor.submit(json!({"value": "Disabled", "destination": PERMANENT}));
        assert_eq!(editor.written().destination, Destination::Permanent);
    }
    let mut state = snapshot(section("env", vec![node("A", vec![json!("1")], vec![])]));
    state
        .section_timing
        .insert("env".into(), "On next session start".into());
    let mut editor = Editor::open(state, "env");
    editor.choose("save");
    assert_eq!(editor.field("destination")["options"], json!([PERMANENT]));
}

#[test]
fn unchanged_and_differing_settings_reconcile_with_the_chosen_destination() {
    for permanent in [false, true] {
        let mut editor = Editor::open(settings(false, false, true), "mouse_mode");
        let destination = if permanent { PERMANENT } else { SESSION };
        editor.submit(json!({"value": "Disabled", "destination": destination}));
        let expected = permanent.then(|| set(&["mouse_mode"], Some(mouse(json!(false)))));
        assert_eq!(
            editor.written().patches,
            expected.into_iter().collect::<Vec<_>>()
        );
    }
    for saved in [false, true] {
        let mut editor = Editor::open(settings(!saved, !saved, saved), "mouse_mode");
        editor.submit(json!({"value": "Enabled", "destination": PERMANENT}));
        assert_eq!(
            editor.written().patches,
            [set(&["mouse_mode"], Some(mouse(json!(true))))]
        );
    }
}

#[test]
fn a_conflict_keeps_the_form_and_a_reload_reapplies_the_draft() {
    for permanent in [false, true] {
        let destination = if permanent { PERMANENT } else { SESSION };
        let mut editor = Editor::open(settings(false, false, true), "mouse_mode");
        let form = editor.view.clone();
        editor.state = settings(true, true, true);
        editor.state.revision = "fresh".into();
        let values = json!({"value": "Disabled", "destination": destination});
        let error = editor.try_submit(values.clone()).unwrap_err();
        assert_eq!(
            error,
            "Configuration changed. Reload before applying your draft."
        );
        assert_eq!(editor.view, form);
        editor.act("reload", values.clone());
        assert!(editor.view["title"]
            .as_str()
            .unwrap()
            .starts_with("Configuration reloaded\\. Reapply"));
        editor.approve();
        assert!(editor.writes.is_empty());
        // The current value is another one, so the form shows what it will write.
        assert_eq!(editor.view["title"], "mouse mode");
        assert_eq!(editor.field("value")["initialValue"], "Disabled");
        editor.submit(values);
        // Both clients got their value after the form opened. The saved one was there before.
        assert_eq!(
            editor.view["description"],
            escape_literal("mouse_mode, client 1: true\nmouse_mode, client 2: true")
        );
        assert!(editor.writes.is_empty());
        editor.approve();
        assert_eq!(editor.written().revision, "fresh");
        assert_eq!(
            editor.written().patches,
            [set(&["mouse_mode"], Some(mouse(json!(false))))]
        );
        let saved = [mouse(json!(!permanent))];
        assert_eq!(editor.state.saved, saved);
        for nodes in editor.state.clients.values() {
            assert_eq!(nodes[..], [mouse(json!(false))]);
        }
    }
}

/// The form keeps its value while someone else saves another one for the same setting.
#[test]
fn a_reloaded_setting_is_saved_even_if_it_was_unchanged_when_the_form_opened() {
    let style = |value: &str, saved: &str| {
        let mut state = valued("choice", json!(value), &["full", "titles", "none"]);
        state.saved = vec![mouse(json!(saved))];
        state
    };
    for destination in [SESSION, PERMANENT] {
        let mut editor = Editor::open(style("full", "full"), "mouse_mode");
        editor.state = style("titles", "titles");
        editor.state.revision = "fresh".into();
        let values = json!({"value": "full", "destination": destination});
        editor.try_submit(values.clone()).unwrap_err();
        editor.act("reload", values.clone());
        editor.approve();
        assert_eq!(editor.field("value")["initialValue"], "full");
        editor.submit(values);
        let mut expected = vec![
            "mouse_mode, client 1: titles",
            "mouse_mode, client 2: titles",
        ];
        if destination == PERMANENT {
            expected.insert(0, "mouse_mode, saved configuration: titles");
        }
        assert_eq!(
            editor.view["description"],
            escape_literal(&expected.join("\n"))
        );
        editor.approve();
        editor.written();
        assert_eq!(editor.state.clients["1"], [mouse(json!("full"))]);
        assert_eq!(editor.state.clients["2"], [mouse(json!("full"))]);
        let saved = if destination == PERMANENT {
            "full"
        } else {
            "titles"
        };
        assert_eq!(editor.state.saved, [mouse(json!(saved))]);
    }
    // Another file decides the saved value. The form stays open and nothing is written.
    let mut editor = Editor::open(style("full", "full"), "mouse_mode");
    let form = editor.view.clone();
    editor.preview = Some(style("full", "full"));
    let values = json!({"value": "none", "destination": PERMANENT});
    let error = editor.try_submit(values).unwrap_err();
    assert!(error.contains("Nothing was saved"), "{error}");
    assert_eq!(editor.view, form);
    assert!(editor.writes.is_empty());
}

/// After a reload the whole section can replace values that the user saw but never edited.
#[test]
fn a_reloaded_section_asks_before_it_changes_saved_entries_that_were_not_edited() {
    let tabs = |entries: &[(&str, &str)]| {
        let entries = entries.iter().map(|(name, value)| location(name, value));
        section("overlay_tab_plugins", entries.collect())
    };
    let opened = tabs(&[("a", "1"), ("b", "1"), ("c", "1")]);
    for (session, line) in [
        (
            tabs(&[("a", "1"), ("b", "1")]),
            "c, saved configuration: location=1",
        ),
        (
            tabs(&[("a", "1"), ("b", "1"), ("c", "theirs")]),
            "c, saved configuration: location=1",
        ),
        (
            tabs(&[("a", "1"), ("b", "1"), ("c", "1"), ("d", "1")]),
            "d, saved configuration: not set",
        ),
    ] {
        let mut editor = Editor::open(refreshed(opened.clone()), "overlay_tab_plugins");
        editor.choose_all(&["entry:1", "edit"]);
        editor.submit(json!({"prop:location": "mine"}));
        editor.choose("save");
        editor.state = layers(session.clone(), session, opened.clone());
        editor.state.revision = "newer".into();
        let values = json!({"destination": PERMANENT});
        editor.try_submit(values.clone()).unwrap_err();
        editor.act("reload", values.clone());
        editor.approve();
        editor.submit(values);
        assert_eq!(
            editor.view["title"],
            escape_literal("This change also replaces these values. Continue?")
        );
        assert_eq!(
            editor.view["description"],
            escape_literal(&format!("overlay_tab_plugins / {line}"))
        );
        assert!(editor.writes.is_empty());
        assert_eq!(editor.state.saved[0], opened);
        editor.approve();
        editor.written();
    }
}

#[test]
fn a_changed_section_names_the_session_values_that_a_permanent_save_leaves_out() {
    let plugins = |a: &str, b: &str| section("plugins", vec![location("a", a), location("b", b)]);
    let state = || {
        layers(
            plugins("tried", "1"),
            plugins("tried", "1"),
            plugins("1", "1"),
        )
    };
    let mut editor = Editor::open(state(), "plugins");
    let list = editor.view.clone();
    // An unchanged section saves the session values, so the form leaves nothing out.
    editor.choose("save");
    assert_eq!(editor.view["description"], section_help("plugins"));
    editor.back(&list);
    editor.choose_all(&["entry:1", "edit"]);
    editor.submit(json!({"prop:location": "mine"}));
    editor.choose("save");
    let note = "\nSave permanently leaves out these session changes unless you confirm a wider save:\nplugins / a: location=tried";
    let expected = format!("{}{}", section_help("plugins"), escape_literal(note));
    assert_eq!(editor.view["description"], expected);
    editor.apply(PERMANENT);
    assert_eq!(editor.written().patches.len(), 1);
    assert_eq!(editor.state.saved, [plugins("1", "mine")]);

    // Editing that entry saves it, so nothing is left out.
    let mut editor = Editor::open(state(), "plugins");
    editor.choose_all(&["entry:0", "edit"]);
    editor.submit(json!({"prop:location": "mine"}));
    editor.choose("save");
    assert_eq!(editor.view["description"], section_help("plugins"));

    // Many changes do not push the fields off the form.
    let many = |value: &str| {
        let entries = (0..9).map(|index| location(&format!("p{index}"), value));
        section("plugins", entries.collect())
    };
    let mut editor = Editor::open(layers(many("2"), many("2"), many("1")), "plugins");
    editor.choose_all(&["entry:0", "edit"]);
    editor.submit(json!({"prop:location": "mine"}));
    editor.choose("save");
    let description = editor.view["description"].as_str().unwrap();
    assert!(description.ends_with("…and 5 more values"), "{description}");
}

#[test]
fn removing_a_setting_asks_first_and_names_the_values_it_replaces() {
    let mut editor = Editor::open(settings(true, false, true), "mouse_mode");
    let form = editor.view.clone();
    editor.choose("unset");
    assert_eq!(
        editor.view["title"],
        escape_literal(
            "Remove this configured value? The setting's automatic behavior will apply."
        )
    );
    editor.approve();
    editor.apply(SESSION);
    assert_eq!(editor.view["confirmation"], true);
    assert_eq!(
        editor.view["description"],
        escape_literal("mouse_mode, client 2: false")
    );
    assert!(editor.writes.is_empty());
    // Going back to the form leaves no pending removal.
    editor.view = form;
    editor.submit(json!({"value": "Disabled", "destination": SESSION}));
    assert_eq!(
        editor.written().patches,
        [set(&["mouse_mode"], Some(mouse(json!(false))))]
    );

    let mut editor = Editor::open(settings(true, false, true), "mouse_mode");
    editor.choose("unset");
    editor.approve();
    editor.apply(SESSION);
    editor.approve();
    assert_eq!(editor.written().patches, [set(&["mouse_mode"], None)]);
}

#[test]
fn resets_preview_their_effect_at_the_revision_of_the_form() {
    for (label, destination) in [
        (SESSION, Destination::Session),
        (PERMANENT, Destination::Permanent),
    ] {
        // The saved value survives, so there is nothing to approve.
        let mut editor = Editor::open(settings(false, false, true), "mouse_mode");
        editor.choose("reset");
        let fields = editor.view["fields"].as_array().unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0]["id"], "destination");
        editor.preview = Some(settings(true, true, true));
        editor.apply(label);
        let edit = editor.written();
        assert_eq!(edit.reset, [["mouse_mode"]]);
        assert!(edit.patches.is_empty());
        assert_eq!(edit.destination, destination);
        assert_eq!(editor.previews.len(), 1);
        assert_eq!(editor.previews[0].revision, "opening-revision");
        assert_eq!(editor.previews[0].reset, edit.reset);
    }
    let mut editor = Editor::open(settings(false, false, true), "mouse_mode");
    editor.choose("reset");
    let form = editor.view.clone();
    editor.refusals = ["The disk is gone".into()].into();
    let error = editor.try_submit(json!({"destination": PERMANENT}));
    assert_eq!(error.unwrap_err(), "The disk is gone");
    assert_eq!(editor.view, form);
    // The reset removes a managed value.
    let mut after = settings(true, true, true);
    after.saved.clear();
    editor.preview = Some(after);
    editor.apply(PERMANENT);
    assert_eq!(
        editor.view["description"],
        escape_literal("mouse_mode, saved configuration: true")
    );
    assert!(editor.writes.is_empty());
    editor.approve();
    assert_eq!(editor.written().reset, [["mouse_mode"]]);
}

#[test]
fn setting_fields_follow_their_kind_and_keep_the_stored_value() {
    let mut state = valued("number", json!(5), &[]);
    state.catalog[0].minimum = Some(0);
    state.catalog[0].maximum = Some(100);
    let mut editor = Editor::open(state.clone(), "mouse_mode");
    let field = editor.field("value");
    assert_eq!(field["type"], "input");
    assert_eq!(field["initialValue"], "5");
    assert_eq!(field["options"]["kind"], "number");
    assert_eq!(field["options"]["minimum"], 0);
    assert_eq!(field["options"]["maximum"], 100);
    let form = editor.view.clone();
    for invalid in ["", "1.5", " 3 ", "+3", "9007199254740992", "101", "雪"] {
        editor
            .try_submit(json!({"value": invalid, "destination": SESSION}))
            .unwrap_err();
        assert_eq!(editor.view, form, "{invalid:?}");
    }
    editor.submit(json!({"value": "12", "destination": SESSION}));
    assert_eq!(
        editor.written().patches,
        [set(&["mouse_mode"], Some(mouse(json!(12))))]
    );

    state.saved = vec![mouse(json!("85%"))];
    state.clients.insert("1".into(), vec![mouse(json!("85%"))]);
    let editor = Editor::open(state, "mouse_mode");
    assert_eq!(editor.field("value")["initialValue"], "85");

    // The catalog no longer offers the current choice.
    let mut editor = Editor::open(valued("choice", json!("old"), &["a", "b"]), "mouse_mode");
    let field = editor.field("value");
    assert_eq!(field["options"], json!(["old", "a", "b"]));
    assert_eq!(field["initialValue"], "old");
    editor.submit(json!({"value": "old", "destination": SESSION}));
    assert!(editor.written().patches.is_empty());

    for (kind, value, shown) in [
        ("file", "/bin/sh", "file"),
        ("directory", "/tmp", "directory"),
        ("text", "  two\n\tlines ", "multiline"),
    ] {
        let mut editor = Editor::open(valued(kind, json!(value), &[]), "mouse_mode");
        let field = editor.field("value");
        assert_eq!(field["initialValue"], value, "{kind}");
        let kind = match field["type"].as_str() {
            Some("directory") => "directory",
            _ => field["options"]["kind"].as_str().unwrap(),
        };
        assert_eq!(kind, shown);
        editor.choose("state");
        let details = editor.view["text"].as_str().unwrap();
        for part in ["Mouse", "Applies to this session", "Saved", "Client 1"] {
            assert!(details.contains(part), "{details}");
        }
        assert!(details.ends_with("Session override\\: No"));
    }
}

#[test]
fn discovery_covers_settings_sections_entries_and_bindings_in_order() {
    let mut state = snapshot(section(
        "keybinds",
        vec![
            section("normal", vec![binding(&["Ctrl a", "Ctrl b"], &["Quit"])]),
            section("locked", vec![binding(&["Ctrl c"], &["Copy"])]),
        ],
    ));
    let env = section("env", vec![node("MY_*PATH*", vec![json!("x")], vec![])]);
    state.clients.get_mut("1").unwrap().push(env);
    state.sections.push("env".into());
    state.catalog = [
        "copy_command",
        "theme",
        "theme_dark",
        "theme_light",
        "theme_dir",
        "explicit_theme_hue",
        "agent_theme_mapping",
    ]
    .map(setting)
    .into();
    state.sections.push("themes".into());
    let themes = section("themes", vec![leaf("custom")]);
    state.clients.get_mut("1").unwrap().push(themes);
    let mut editor = Editor::start(state);
    let first = "keybinds:0:normal:0:bind:[\"Ctrl a\",\"Ctrl b\"]";
    let second = "keybinds:1:locked:0:bind:[\"Ctrl c\"]";
    assert_eq!(
        editor.search(""),
        [
            "copy_command",
            "keybinds",
            "keybinds:0:normal",
            "keybinds:1:locked",
            "env",
            "env:0:MY_*PATH*",
            first,
            second
        ]
    );
    let labels: Vec<_> = editor.found.iter().map(|entry| &entry["label"]).collect();
    assert_eq!(*labels[0], "copy command…");
    assert_eq!(*labels[5], escape_literal("env: MY_*PATH*…"));
    assert_eq!(
        *labels[6],
        escape_literal("keybinding normal: Ctrl a Ctrl b…")
    );
    assert!(editor.found.iter().all(|entry| entry["description"] == ""));
    for (query, ids) in [
        ("clipboard", &["copy_command"][..]),
        ("keybindings QUIT", &[first]),
        ("my_*path*", &["env:0:MY_*PATH*"]),
        ("ctrl locked", &[second]),
        ("theme", &[]),
        ("custom", &[]),
    ] {
        assert_eq!(editor.search(query), ids, "{query}");
    }
    assert!(editor.search("keybindings").contains(&"keybinds".into()));
}

#[test]
fn odd_names_and_large_configurations_still_give_a_valid_list() {
    let mut children: Vec<_> = (0..300)
        .map(|index| location(&format!("plugin{index}"), "x"))
        .collect();
    children[0].name = "a\tb\u{1b}[31m*".into();
    children[1].name = "\u{7}".into();
    children[2].name = "long".repeat(1000);
    let mut editor = Editor::start(snapshot(section("plugins", children)));
    let ids = editor.search("");
    assert_eq!(ids.len(), RESULTS);
    for entry in &editor.found {
        let label = entry["label"].as_str().unwrap();
        assert!(!label.trim().is_empty() && !label.contains(char::is_control));
        assert!(label.chars().count() < 1000);
    }
    assert_eq!(editor.search("plugin299").len(), 1);
}

#[test]
fn discovered_positions_select_repeated_entries_and_refuse_a_changed_revision() {
    let groups = ["normal", "locked"].map(|mode| {
        let action = if mode == "normal" { "Quit" } else { "Copy" };
        node(
            "shared_among",
            vec![json!(mode)],
            vec![binding(&["Ctrl a"], &[action])],
        )
    });
    let state = snapshot(section("keybinds", groups.into()));
    let mut editor = Editor::open(state.clone(), "keybinds:1:shared_among");
    editor.choose("edit");
    assert_eq!(editor.field("arg:0")["initialValue"], "locked");
    let mut editor = Editor::open(state, "keybinds:1:shared_among:0:bind:[\"Ctrl a\"]");
    editor.choose("children");
    assert_eq!(editor.entries(), ["1\\. Copy"]);

    let state = snapshot(section(
        "context_menu",
        vec![leaf("separator"), leaf("item"), leaf("separator")],
    ));
    let mut editor = Editor::start(state);
    let list = editor.view.clone();
    let last = editor.handle("context_menu:2:separator");
    editor.state.revision = "changed".into();
    let error = editor.execute(&last, None).unwrap_err();
    assert_eq!(
        error,
        "Configuration changed. Search again before selecting an entry."
    );
    editor.view = list;
    editor.found.clear();
    editor.choose("context_menu:2:separator");
    editor.choose("remove");
    editor.approve();
    assert_eq!(editor.entries(), ["1\\. separator", "2\\. item"]);
    editor.choose("save");
    editor.apply(SESSION);
    assert_eq!(
        editor.written().patches,
        [set(
            &["context_menu"],
            Some(section(
                "context_menu",
                vec![leaf("separator"), leaf("item")]
            ))
        )]
    );
}

#[test]
fn actions_keep_the_chosen_order() {
    let state = snapshot(keymap(vec![binding(
        &["Ctrl x"],
        &["Copy", "Quit", "Detach"],
    )]));
    let mut editor = Editor::open(state, "keybinds");
    editor.choose_all(&["entry:0", "children", "entry:0", "children"]);
    editor.choose_all(&["entry:0", "down", "entry:2", "up", "entry:0", "up"]);
    assert_eq!(editor.entries(), ["1\\. Quit", "2\\. Detach", "3\\. Copy"]);
    assert!(editor.writes.is_empty() && editor.previews.is_empty());
    editor.choose("save");
    editor.apply(SESSION);
    assert_eq!(
        editor.written().patches,
        [set(
            &["keybinds", "normal", "bind:[\"Ctrl x\"]"],
            Some(binding(&["Ctrl x"], &["Quit", "Detach", "Copy"]))
        )]
    );
}

#[test]
fn oversized_binding_collision_leaves_the_draft_unchanged() {
    let mut occupied = binding(&["Ctrl b"], &["WriteChars", "Quit"]);
    occupied.children[0].arguments = vec![json!("x".repeat(DETAIL_CHARS))];
    let mut state = snapshot(keymap(vec![occupied.clone()]));
    state
        .templates
        .insert("keybinds/*".into(), vec![binding(&["Ctrl x"], &["Copy"])]);
    let mut editor = Editor::open(state, "keybinds:0:normal");
    editor.choose_all(&["children", "add", "template:0"]);
    let error = editor
        .try_submit(json!({"name": "bind", "arg:0": "Ctrl b"}))
        .unwrap_err();
    assert!(error.contains("too long"), "{error}");
    editor.submit(json!({"name": "bind", "arg:0": "Ctrl y"}));
    editor.approve();
    editor.choose("save");
    editor.apply(SESSION);
    assert_eq!(
        editor.state.clients["1"][0],
        keymap(vec![occupied, binding(&["Ctrl y"], &["Copy"])])
    );
}

#[test]
fn bindings_name_existing_actions_and_move_only_the_claimed_chords() {
    let mut state = snapshot(keymap(vec![
        binding(&["Ctrl a"], &["Copy"]),
        binding(&["Ctrl b", "Ctrl c"], &["Quit"]),
    ]));
    state
        .templates
        .insert("keybinds/*".into(), vec![binding(&["Ctrl x"], &["Copy"])]);
    let mut editor = Editor::open(state.clone(), "keybinds:0:normal");
    editor.choose_all(&["children", "add", "template:0"]);
    assert_eq!(editor.view["submitLabel"], "Keep in draft");
    assert_eq!(editor.field("arg:0")["options"]["kind"], "key");
    editor.submit(json!({"name": "bind", "arg:0": "Ctrl b"}));
    assert_eq!(
        editor.view["title"],
        escape_literal("Replace binding Ctrl b? Existing actions: Quit")
    );
    let confirmation = editor.view.clone();
    editor.approve();
    assert_eq!(editor.entries().len(), 3);
    editor.choose("save");
    editor.apply(PERMANENT);
    let target = |chord: &str| ["keybinds", "normal", chord].map(str::to_owned).to_vec();
    let patches = &editor.written().patches;
    assert_eq!(patches.len(), 1, "{patches:?}");
    assert_eq!(patches[0].path, target("bind:[\"Ctrl b\"]"));
    assert_eq!(patches[0].node, Some(binding(&["Ctrl b"], &["Copy"])));
    assert_eq!(confirmation["confirmation"], true);

    // A free chord still asks.
    let mut editor = Editor::open(state, "keybinds:0:normal");
    editor.choose_all(&["children", "add", "template:0"]);
    editor.submit(json!({"name": "bind", "arg:0": "Ctrl y"}));
    assert_eq!(
        editor.view["title"],
        escape_literal("Replace binding Ctrl y? Existing actions: none")
    );
}

#[test]
fn confirmation_shows_the_action_that_overrides_a_new_chord() {
    let keep = binding(&["Ctrl a"], &["Copy"]);
    let mut state = snapshot(keymap(vec![keep.clone()]));
    let saved = keymap(vec![keep, binding(&["Alt q"], &["Quit"])]);
    state.saved = vec![saved.clone()];
    state
        .templates
        .insert("keybinds/*".into(), vec![binding(&["Ctrl x"], &["Copy"])]);
    let mut editor = Editor::open(state, "keybinds:0:normal");
    editor.choose_all(&["children", "add", "template:0"]);
    editor.submit(json!({"name":"bind", "arg:0":"Alt q"}));
    editor.approve();
    editor.choose("save");
    editor.preview = Some(snapshot(saved));
    editor.apply(PERMANENT);
    assert!(editor.writes.is_empty());
    assert_eq!(
        editor.view["description"],
        escape_literal("keybinds / normal / Alt q, client 1: not set (after applying: Quit)")
    );
}

#[test]
fn wider_plugin_save_corrects_the_session_exclusion_before_approval() {
    let mut state = snapshot(section(
        "load_plugins",
        vec![leaf("yinz:strider"), leaf("file:///b/plugin.kdl")],
    ));
    state.saved[0].children.pop();
    state
        .templates
        .insert("load_plugins".into(), vec![leaf("file:/a/plugin.kdl")]);
    let mut editor = Editor::open(state, "load_plugins");
    editor.choose_all(&["add", "template:0"]);
    editor.submit(json!({"name":"file:/a/plugin.kdl"}));
    editor.choose("save");
    assert!(
        editor.view["description"]
            .as_str()
            .unwrap()
            .contains(&escape_literal("file:///b/plugin.kdl")),
        "{}",
        editor.view
    );
    editor.respell = |section| {
        for plugin in &mut section.children {
            if plugin.name == "file:/a/plugin.kdl" {
                plugin.name = "file:///a/plugin.kdl".into();
            }
        }
    };
    editor.apply(PERMANENT);
    assert!(editor.writes.is_empty());
    assert_eq!(
        editor.view["description"],
        escape_literal(
            "load_plugins / file:///b/plugin.kdl, saved configuration: not set (after saving: present)"
        )
    );
    editor.approve();
    assert_eq!(editor.written().patches[0].path, ["load_plugins"]);
}

#[test]
fn replaced_values_in_other_layers_need_approval() {
    let keys = |action: &str| {
        keymap(vec![
            binding(&["Ctrl a"], &["Copy"]),
            binding(&["Ctrl b"], &[action]),
        ])
    };
    let plugins =
        |value: &str| section("plugins", vec![location("a", "same"), location("b", value)]);
    let mut bindings = layers(keys("Quit"), keys("Detach"), keys("NoOp"));
    bindings
        .templates
        .insert("keybinds/*".into(), vec![leaf("bind")]);
    let mut aliases = layers(plugins("one"), plugins("two"), plugins("three"));
    aliases
        .templates
        .insert("plugins".into(), vec![location("b", "new")]);
    type Step = fn(&mut Editor);
    let rebind: Step = |editor| {
        editor.choose_all(&["entry:0", "children", "entry:0", "edit"]);
        editor.submit(json!({"name": "bind", "arg:0": "Ctrl b"}));
        editor.approve();
    };
    let unbind: Step = |editor| {
        editor.choose_all(&["entry:0", "children", "entry:1", "remove"]);
        editor.approve();
    };
    let rename: Step = |editor| {
        editor.choose_all(&["entry:0", "edit"]);
        editor.submit(json!({"name": "b"}));
        assert_eq!(
            editor.view["title"],
            escape_literal("Replace b? Existing entry: location=one")
        );
        editor.approve();
    };
    let add: Step = |editor| {
        editor.choose_all(&["add", "template:0"]);
        editor.submit(json!({"name": "b"}));
        editor.approve();
    };
    let remove: Step = |editor| {
        editor.choose_all(&["entry:1", "remove"]);
        editor.approve();
    };
    for (state, step, entry, other, saved) in [
        (
            &bindings,
            rebind,
            "keybinds / normal / Ctrl b",
            "Detach",
            "NoOp",
        ),
        (
            &bindings,
            unbind,
            "keybinds / normal / Ctrl b",
            "Detach",
            "NoOp",
        ),
        (
            &aliases,
            rename,
            "plugins / b",
            "location=two",
            "location=three",
        ),
        (
            &aliases,
            add,
            "plugins / b",
            "location=two",
            "location=three",
        ),
        (
            &aliases,
            remove,
            "plugins / b",
            "location=two",
            "location=three",
        ),
    ] {
        for destination in [SESSION, PERMANENT] {
            let mut editor = Editor::open(state.clone(), &state.sections[0]);
            step(&mut editor);
            editor.choose("save");
            editor.apply(destination);
            assert!(editor.writes.is_empty(), "{}", editor.view);
            let mut expected = vec![format!("{entry}, client 2: {other}")];
            if destination == PERMANENT {
                expected.insert(0, format!("{entry}, saved configuration: {saved}"));
            }
            assert_eq!(
                editor.view["description"],
                escape_literal(&expected.join("\n"))
            );
            editor.approve();
            assert!(!editor.written().patches.is_empty());
        }
    }
}

#[test]
fn leaving_an_editor_writes_nothing() {
    let mut state = snapshot(section("plugins", vec![location("a", "one")]));
    state.clients.insert(
        "2".into(),
        vec![section("plugins", vec![location("a", "two")])],
    );
    let mut editor = Editor::open(state, "plugins");
    editor.choose_all(&["entry:0"]);
    let menu = editor.view.clone();
    editor.choose("remove");
    // Back from the confirmation keeps the entry.
    editor.view = menu.clone();
    editor.found.clear();
    editor.choose("edit");
    editor.act(
        "add-argument",
        json!({"name": "a", "prop:location": "typed"}),
    );
    // Back from a form drops what it held.
    editor.view = menu.clone();
    editor.found.clear();
    editor.choose("edit");
    assert_eq!(editor.field("prop:location")["initialValue"], "one");
    editor.view = menu;
    editor.found.clear();
    editor.choose("remove");
    editor.approve();
    editor.choose("save");
    editor.apply(SESSION);
    assert_eq!(editor.view["confirmation"], true);
    let dismiss = |opening| Message::Dismiss { opening };
    editor.steps.push(dismiss(1));
    assert!(editor.writes.is_empty());
}

#[test]
fn entries_gain_lose_and_rename_values_in_the_draft() {
    let mut state = snapshot(keymap(vec![binding(&["Ctrl a"], &["NewPane"])]));
    let mut pane = leaf("NewPane");
    pane.arguments = vec![json!("left"), json!(3)];
    state.clients.get_mut("1").unwrap()[0].children[0].children[0].children = vec![pane.clone()];
    state.saved = state.clients["1"].clone();
    state.action_properties.insert(
        "NewPane".into(),
        BTreeMap::from([
            ("name".into(), ActionPropertyValue::String("title".into())),
            ("floating".into(), ActionPropertyValue::Bool(true)),
        ]),
    );
    state.action_children.insert(
        "NewPane".into(),
        vec![node("cwd", vec![json!("/tmp")], vec![])],
    );
    let mut editor = Editor::open(state, "keybinds:0:normal:0:bind:[\"Ctrl a\"]");
    editor.choose_all(&["children", "entry:0", "edit"]);
    assert_eq!(editor.field("arg:1")["options"]["kind"], "number");
    let error = editor.try_submit(json!({"name": " "})).unwrap_err();
    assert_eq!(error, "Name is required");
    // Each action keeps what was typed before it.
    editor.act("add-property", json!({"arg:0": "right", "arg:1": "4"}));
    assert_eq!(editor.search(""), ["floating", "name"]);
    editor.choose("floating");
    assert_eq!(editor.field("value")["initialValue"], "Enabled");
    editor.submit(json!({"value": "Disabled"}));
    assert_eq!(editor.field("arg:0")["initialValue"], "right");
    editor.act("add-argument", json!({}));
    editor
        .try_submit(json!({"name": "", "type": "Boolean", "value": "yes"}))
        .unwrap_err();
    editor.submit(json!({"name": "", "type": "Text", "value": "extra"}));
    editor.act("remove-value", json!({}));
    assert_eq!(
        editor.search(""),
        ["arg:0", "arg:1", "arg:2", "prop:floating"]
    );
    editor.choose("arg:0");
    editor.submit(json!({}));
    editor.choose_all(&["children", "add", "template:0"]);
    assert_eq!(editor.field("arg:0")["options"]["kind"], "directory");
    editor.submit(json!({"arg:0": "/var"}));
    assert_eq!(editor.entries(), ["1\\. cwd"]);
    editor.choose("save");
    editor.apply(SESSION);
    let mut changed = pane;
    changed.arguments = vec![json!(4), json!("extra")];
    changed.properties.insert("floating".into(), json!(false));
    changed.children = vec![node("cwd", vec![json!("/var")], vec![])];
    let patches = &editor.written().patches;
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0].node.as_ref().unwrap().children, [changed]);
}

#[test]
fn unknown_entries_take_named_properties() {
    let state = snapshot(section("plugins", vec![location("a", "one")]));
    let mut editor = Editor::open(state, "plugins");
    editor.choose_all(&["entry:0", "edit"]);
    editor.act("add-property", json!({}));
    editor
        .try_submit(json!({"name": "", "type": "Text", "value": ""}))
        .unwrap_err();
    editor.submit(json!({"name": "a\tb", "type": "Number", "value": "7"}));
    assert_eq!(editor.field("prop:a\\u0009b")["initialValue"], "7");
    editor.submit(json!({"prop:a\\u0009b": "8"}));
    editor.choose("save");
    editor.apply(SESSION);
    let node = editor.written().patches[0].node.clone().unwrap();
    assert_eq!(node.properties["a\tb"], json!(8));
    // Without a template, an added entry starts blank.
    let mut editor = Editor::open(snapshot(section("plugins", vec![])), "plugins");
    editor.choose_all(&["add", "template:0"]);
    assert_eq!(editor.field("name")["initialValue"], "entry");
}

#[test]
fn entries_with_many_fields_edit_one_at_a_time() {
    let state = snapshot(section("plugins", vec![many_fields()]));
    let mut editor = Editor::open(state, "plugins");
    editor.choose_all(&["entry:0", "edit"]);
    assert_eq!(editor.view["type"], "actions");
    assert_eq!(editor.search("").len(), FORM_FIELDS + 1);
    editor.choose("prop:key07");
    assert_eq!(editor.view["fields"].as_array().unwrap().len(), 1);
    editor.submit(json!({"prop:key07": "changed"}));
    editor.choose("save");
    editor.apply(SESSION);
    let node = editor.written().patches[0].node.clone().unwrap();
    assert_eq!(node.properties["key07"], "changed");
    assert_eq!(node.properties["key08"], "8");
}

fn many_fields() -> Node {
    let mut plugin = leaf("a");
    plugin.properties = (0..FORM_FIELDS)
        .map(|index| (format!("key{index:02}"), json!(index.to_string())))
        .collect();
    plugin
}

#[test]
fn going_back_to_the_field_list_keeps_earlier_fields() {
    let state = snapshot(section("plugins", vec![many_fields()]));
    let mut editor = Editor::open(state, "plugins");
    editor.choose_all(&["entry:0", "edit"]);
    let fields = editor.view.clone();
    editor.choose("prop:key07");
    let field = editor.view.clone();
    editor.submit(json!({"prop:key07": "first"}));
    // Correct the same field, then go back further and change another one.
    editor.back(&field);
    editor.submit(json!({"prop:key07": "better"}));
    editor.back(&fields);
    editor.choose("prop:key08");
    editor.submit(json!({"prop:key08": "second"}));
    editor.back(&fields);
    editor.choose("prop:key07");
    assert_eq!(editor.field("prop:key07")["initialValue"], "better");
    editor.back(&fields);
    editor.choose("name");
    editor.submit(json!({"name": "b"}));
    editor.choose("save");
    editor.apply(SESSION);
    let patches = &editor.written().patches;
    let node = patches.iter().find_map(|patch| patch.node.clone()).unwrap();
    let mut expected = many_fields();
    expected.name = "b".into();
    expected.properties.insert("key07".into(), json!("better"));
    expected.properties.insert("key08".into(), json!("second"));
    assert_eq!(node, expected);
}

#[test]
fn back_to_intermediate_write_form_rejects_overlapping_additions() {
    let write = |args| node("Write", args, vec![]);
    let entry = section("First", vec![write(vec![json!(65)])]);
    let state = snapshot(section("context_menu", vec![entry]));
    let mut editor = Editor::open(state, "context_menu");
    editor.choose_all(&["entry:0", "children", "entry:0"]);
    let menu = editor.view.clone();
    editor.choose("edit");
    editor.act("add-argument", json!({}));
    editor.submit(json!({"type": "Number", "value": "66"}));
    let intermediate = editor.view.clone();
    editor.act("add-argument", json!({}));
    editor.submit(json!({"type": "Number", "value": "67"}));
    editor.submit(json!({}));

    editor.back(&intermediate);
    for byte in ["66", "68"] {
        let error = editor.try_submit(json!({"arg:1": byte})).unwrap_err();
        assert!(error.contains("open the fields"), "{error}");
        assert_eq!(editor.view, intermediate);
    }
    editor.back(&menu);
    editor.choose("edit");
    assert_eq!(editor.field("arg:1")["initialValue"], "66");
    editor.submit(json!({"arg:1": "68"}));
    editor.choose("save");
    editor.apply(SESSION);
    assert_eq!(
        editor.state.clients["1"][0].children[0].children,
        [write(vec![json!(65), json!(68), json!(67)])]
    );
}

#[test]
fn back_to_argument_corrects_an_existing_write() {
    for replace_slot in [false, true] {
        let write = |args| node("Write", args, vec![]);
        let entry = section("First", vec![write(vec![json!(65)])]);
        let state = snapshot(section("context_menu", vec![entry]));
        let mut editor = Editor::open(state, "context_menu");
        editor.choose_all(&["entry:0", "children"]);
        let actions = editor.view.clone();
        editor.choose_all(&["entry:0", "edit"]);
        editor.act("add-argument", json!({}));
        let argument = editor.view.clone();
        let number = |byte| json!({"type": "Number", "value": byte});
        editor.submit(number("66"));
        editor.submit(json!({}));
        editor.back(&argument);
        editor.submit(number("67"));
        editor.submit(json!({}));
        if replace_slot {
            editor.choose("edit");
            editor.act("remove-value", json!({}));
            editor.choose("arg:1");
            editor.act("add-argument", json!({}));
            editor.submit(number("67"));
            editor.submit(json!({}));
            editor.back(&argument);
            let error = editor.try_submit(number("68")).unwrap_err();
            assert!(error.contains("open the fields"), "{error}");
        }
        editor.back(&actions);
        editor.choose("save");
        editor.apply(SESSION);
        assert_eq!(
            editor.state.clients["1"][0].children[0].children,
            [write(vec![json!(65), json!(67)])]
        );
    }
}

#[test]
fn back_to_argument_corrects_the_same_action() {
    let mut state = snapshot(section("context_menu", vec![section("First", vec![])]));
    state
        .templates
        .insert("context_menu/*".into(), vec![leaf("Write")]);
    let mut editor = Editor::open(state, "context_menu");
    editor.choose_all(&["entry:0", "children"]);
    let actions = editor.view.clone();
    let add = |editor: &mut Editor| {
        editor.choose_all(&["add", "template:0"]);
        editor.act("add-argument", json!({}));
    };
    let keep = |editor: &mut Editor, byte: &str| {
        editor.submit(json!({"type": "Number", "value": byte}));
        editor.submit(json!({}));
    };
    add(&mut editor);
    let argument = editor.view.clone();
    keep(&mut editor, "65");
    editor.back(&argument);
    keep(&mut editor, "66");
    editor.back(&actions);
    add(&mut editor);
    keep(&mut editor, "67");
    editor.choose("save");
    editor.apply(SESSION);
    assert_eq!(
        editor.state.clients["1"][0].children[0].children,
        [66, 67].map(|byte| node("Write", vec![json!(byte)], vec![]))
    );
}

#[test]
fn back_to_argument_can_correct_a_replaced_template_byte_twice() {
    let mut state = snapshot(section("context_menu", vec![section("First", vec![])]));
    state.templates.insert(
        "context_menu/*".into(),
        vec![node("Write", vec![json!(65)], vec![])],
    );
    let mut editor = Editor::open(state, "context_menu");
    editor.choose_all(&["entry:0", "children", "add", "template:0"]);
    editor.act("remove-value", json!({}));
    editor.choose("arg:0");
    editor.act("add-argument", json!({}));
    let argument = editor.view.clone();
    editor.submit(json!({"type": "Number", "value": "66"}));
    editor.submit(json!({}));
    for byte in ["67", "68"] {
        editor.back(&argument);
        editor.submit(json!({"type": "Number", "value": byte}));
        editor.submit(json!({}));
    }
    editor.choose("save");
    editor.apply(SESSION);
    assert_eq!(
        editor.state.clients["1"][0].children[0].children,
        [node("Write", vec![json!(68)], vec![])]
    );
}

#[test]
fn back_to_argument_rejects_removed_or_shifted_bytes() {
    for (before_keep, first, second) in [(false, 65, 66), (true, 66, 67), (false, 65, 65)] {
        let mut state = snapshot(section("context_menu", vec![section("First", vec![])]));
        let prefix = if before_keep { vec![json!(65)] } else { vec![] };
        state
            .templates
            .insert("context_menu/*".into(), vec![node("Write", prefix, vec![])]);
        let mut editor = Editor::open(state, "context_menu");
        editor.choose_all(&["entry:0", "children"]);
        let actions = editor.view.clone();
        editor.choose_all(&["add", "template:0"]);
        editor.act("add-argument", json!({}));
        let argument = editor.view.clone();
        editor.submit(json!({"type": "Number", "value": first.to_string()}));
        editor.act("add-argument", json!({}));
        editor.submit(json!({"type": "Number", "value": second.to_string()}));
        if !before_keep {
            editor.submit(json!({}));
            editor.choose_all(&["entry:0", "edit"]);
        }
        editor.act("remove-value", json!({}));
        editor.choose("arg:0");
        editor.submit(json!({}));
        editor.back(&argument);
        let error = editor
            .try_submit(json!({"type": "Number", "value": (second + 1).to_string()}))
            .unwrap_err();
        assert!(error.contains("open the fields"), "{error}");
        assert!(editor.writes.is_empty());
        editor.back(&actions);
        editor.choose("save");
        editor.apply(SESSION);
        let expected = if before_keep {
            vec![json!(first), json!(second)]
        } else {
            vec![json!(second)]
        };
        assert_eq!(
            editor.state.clients["1"][0].children[0].children,
            [node("Write", expected, vec![])]
        );
    }
}

#[test]
fn bind_alias_shows_location_in_collision_and_layer_reviews() {
    let plugins = |url| section("plugins", vec![location("bind", url)]);
    let mut state = layers(
        plugins("yinz:strider"),
        plugins("yinz:strider"),
        plugins("yinz:about"),
    );
    state
        .templates
        .insert("plugins".into(), vec![location("bind", "yinz:tab-bar")]);
    let mut editor = Editor::open(state, "plugins");
    editor.choose_all(&["add", "template:0"]);
    editor.submit(json!({}));
    assert_eq!(
        editor.view["title"],
        escape_literal("Replace bind? Existing entry: location=yinz:strider")
    );
    editor.approve();
    editor.choose("save");
    editor.apply(PERMANENT);
    assert!(editor.writes.is_empty());
    assert_eq!(
        editor.view["description"],
        escape_literal("plugins / bind, saved configuration: location=yinz:about")
    );
    editor.approve();
    assert_eq!(editor.state.saved[0], plugins("yinz:tab-bar"));
}

#[test]
fn back_to_a_new_action_corrects_it_and_add_can_repeat_it() {
    let write = |text: &str| node("WriteChars", vec![json!(text)], vec![]);
    let mut state = snapshot(section("context_menu", vec![section("First", vec![])]));
    state
        .templates
        .insert("context_menu/*".into(), vec![write("")]);
    let mut editor = Editor::open(state, "context_menu");
    editor.choose_all(&["entry:0", "children"]);
    let actions = editor.view.clone();
    editor.choose_all(&["add", "template:0"]);
    let form = editor.view.clone();
    editor.submit(json!({"name": "WriteChars", "arg:0": "old"}));
    editor.back(&form);
    editor.submit(json!({"name": "WriteChars", "arg:0": "new"}));
    editor.back(&actions);
    editor.choose_all(&["add", "template:0"]);
    editor.submit(json!({"name": "WriteChars", "arg:0": "again"}));
    editor.choose("save");
    editor.apply(SESSION);
    assert_eq!(
        editor.state.clients["1"][0].children[0].children,
        [write("new"), write("again")]
    );
}

#[test]
fn a_new_entry_with_many_fields_is_added_once() {
    for root in ["plugins", "context_menu"] {
        let mut state = snapshot(section(root, vec![]));
        state.templates.insert(root.into(), vec![many_fields()]);
        let mut editor = Editor::open(state, root);
        editor.choose_all(&["add", "template:0"]);
        let fields = editor.view.clone();
        editor.choose("prop:key07");
        editor.submit(json!({"prop:key07": "first"}));
        assert_eq!(editor.entries(), ["1\\. a"]);
        editor.back(&fields);
        editor.choose("prop:key08");
        editor.submit(json!({"prop:key08": "second"}));
        editor.choose("save");
        editor.apply(SESSION);
        let nodes = &editor.state.clients["1"][0].children;
        assert_eq!(nodes.len(), 1, "{root}");
        assert_eq!(nodes[0].properties["key07"], "first");
        assert_eq!(nodes[0].properties["key08"], "second");
    }
}

#[test]
fn going_back_to_a_form_keeps_what_other_pages_kept() {
    let mut entry = location("a", "one");
    entry.arguments = vec![json!("x")];
    let open = || {
        let state = snapshot(section("plugins", vec![entry.clone()]));
        let mut editor = Editor::open(state, "plugins");
        editor.choose_all(&["entry:0", "edit"]);
        editor
    };
    let add = |editor: &mut Editor, typed: Value, value: &str| {
        editor.act("add-argument", typed);
        editor.submit(json!({"name": "", "type": "Text", "value": value}));
    };
    let typed = json!({"name": "a", "arg:0": "y", "prop:location": "one"});
    let mut editor = open();
    let form = editor.view.clone();
    add(&mut editor, typed.clone(), "extra");
    editor.submit(json!({}));
    // The first form does not show the added argument.
    editor.back(&form);
    editor.submit(typed.clone());
    editor.back(&form);
    let mut later = typed;
    later["arg:0"] = json!("z");
    add(&mut editor, later, "more");
    assert_eq!(editor.field("arg:1")["initialValue"], "extra");
    assert_eq!(editor.field("arg:2")["initialValue"], "more");
    editor.submit(json!({"prop:location": "two"}));
    editor.choose("save");
    editor.apply(SESSION);
    let node = editor.written().patches[0].node.clone().unwrap();
    assert_eq!(node.arguments, ["z", "extra", "more"]);
    assert_eq!(node.properties["location"], "two");

    // Two pages changed the same value, or one removed an argument that the other changed.
    let mut editor = open();
    let form = editor.view.clone();
    add(&mut editor, json!({}), "extra");
    editor.submit(json!({"prop:location": "two"}));
    editor.back(&form);
    let error = editor
        .try_submit(json!({"prop:location": "three"}))
        .unwrap_err();
    assert!(error.contains("Another page changed"), "{error}");
    assert_eq!(editor.view, form);
    let mut editor = open();
    let form = editor.view.clone();
    editor.choose_all(&["remove-value", "arg:0"]);
    editor.submit(json!({}));
    editor.back(&form);
    editor.try_submit(json!({"arg:0": "y"})).unwrap_err();
    editor.submit(json!({"arg:0": "x", "prop:location": "two"}));
    editor.choose("save");
    editor.apply(SESSION);
    let node = editor.written().patches[0].node.clone().unwrap();
    assert!(node.arguments.is_empty());
    assert_eq!(node.properties["location"], "two");
}

#[test]
fn an_approved_binding_change_cannot_undo_a_later_edit() {
    let mut bind = binding(&["Ctrl a"], &["Quit"]);
    bind.properties.insert("note".into(), json!("one"));
    let state = snapshot(keymap(vec![bind]));
    let mut editor = Editor::open(state, "keybinds:0:normal:0:bind:[\"Ctrl a\"]");
    editor.choose("edit");
    editor.submit(json!({"prop:note": "two"}));
    let question = editor.view.clone();
    editor.approve();
    editor.choose("edit");
    editor.submit(json!({"prop:note": "three"}));
    editor.approve();
    editor.back(&question);
    let error = editor.try_submit(json!({})).unwrap_err();
    assert!(error.contains("review the replacement again"), "{error}");
}

#[test]
fn a_kept_chord_can_be_corrected_on_the_same_form() {
    let state = snapshot(keymap(vec![binding(&["Ctrl a"], &["Quit"])]));
    let mut editor = Editor::open(state, "keybinds:0:normal:0:bind:[\"Ctrl a\"]");
    editor.choose("edit");
    let form = editor.view.clone();
    for chord in ["ctrl b", "ctrl b", "ctrl c"] {
        editor.back(&form);
        editor.submit(json!({"name": "bind", "arg:0": chord}));
        editor.approve();
    }
    editor.choose("save");
    editor.apply(SESSION);
    let mode = &editor.state.clients["1"][0].children[0];
    assert_eq!(mode.children, [binding(&["Ctrl c"], &["Quit"])]);
}

#[test]
fn unchanged_sections_keep_the_session_values_when_saved() {
    let plugins = |value: &str| section("plugins", vec![location("a", value)]);
    let state = layers(plugins("tried"), plugins("tried"), plugins("one"));
    let mut editor = Editor::open(state, "plugins:0:a");
    editor.choose("save");
    let form = editor.view.clone();
    editor.apply(PERMANENT);
    assert_eq!(
        editor.view["description"],
        escape_literal("plugins / a, saved configuration: location=one")
    );
    assert!(editor.writes.is_empty());
    editor.approve();
    assert_eq!(
        editor.written().patches,
        [set(&["plugins", "a"], Some(location("a", "tried")))]
    );
    // The file now holds the shown values, so there is nothing left to write.
    editor.writes.clear();
    let mut editor = Editor::open(editor.state, "plugins:0:a");
    editor.choose("save");
    editor.apply(PERMANENT);
    assert!(editor.written().patches.is_empty());

    // The session already has the shown values.
    let state = layers(plugins("tried"), plugins("tried"), plugins("one"));
    let mut editor = Editor::open(state, "plugins:0:a");
    editor.choose("save");
    assert_eq!(editor.view["fields"], form["fields"]);
    editor.apply(SESSION);
    assert!(editor.written().patches.is_empty());
}

#[test]
fn a_reload_names_the_values_that_unedited_fields_replace() {
    let plugins = |cwd: &str| {
        let mut entry = location("a", "one");
        entry.properties.insert("cwd".into(), json!(cwd));
        section("plugins", vec![entry])
    };
    for destination in [SESSION, PERMANENT] {
        let state = layers(plugins("/session"), plugins("/saved"), plugins("/saved"));
        let mut editor = Editor::open(state, "plugins:0:a");
        editor.choose("edit");
        editor.submit(json!({"prop:location": "mine"}));
        editor.choose("save");
        editor.state = layers(plugins("/saved"), plugins("/saved"), plugins("/saved"));
        editor.state.revision = "fresh".into();
        let values = json!({"destination": destination});
        editor.act("reload", values.clone());
        editor.approve();
        editor.submit(values);
        let mut owners = vec!["client 1", "client 2"];
        if destination == PERMANENT {
            owners.insert(0, "saved configuration");
        }
        let lines = owners.iter();
        let lines: Vec<_> = lines
            .map(|owner| format!("plugins / a, {owner}: cwd=/saved location=one"))
            .collect();
        assert_eq!(
            editor.view["description"],
            escape_literal(&lines.join("\n"))
        );
        assert!(editor.writes.is_empty());
    }
}

#[test]
fn a_reload_still_writes_edits_that_another_client_already_applied() {
    let plugins = |a: &str, b: &str| section("plugins", vec![location("a", a), location("b", b)]);
    // What the clients hold when the draft is submitted.
    let partly = [plugins("mine", "one"), plugins("mine", "one")];
    let own_client = [plugins("mine", "mine"), plugins("one", "one")];
    for (clients, destination) in [
        (&partly, SESSION),
        (&partly, PERMANENT),
        (&own_client, SESSION),
        (&own_client, PERMANENT),
    ] {
        let opened = plugins("one", "one");
        let mut editor = Editor::open(snapshot(opened.clone()), "plugins");
        for entry in ["entry:0", "entry:1"] {
            let list = editor.view.clone();
            editor.choose_all(&[entry, "edit"]);
            editor.submit(json!({"prop:location": "mine"}));
            editor.back(&list);
        }
        editor.choose("save");
        let [first, second] = clients.clone();
        editor.state = layers(first, second, opened.clone());
        editor.state.revision = "fresh".into();
        let values = json!({"destination": destination});
        editor.try_submit(values.clone()).unwrap_err();
        editor.act("reload", values.clone());
        editor.approve();
        editor.submit(values);
        let edit = editor.written().clone();
        assert_eq!(edit.revision, "fresh");
        let drafted = [plugins("mine", "mine")];
        assert_eq!(editor.state.clients["1"], drafted);
        assert_eq!(editor.state.clients["2"], drafted);
        let saved = if destination == PERMANENT {
            drafted
        } else {
            [opened]
        };
        assert_eq!(editor.state.saved, saved);
    }
}

#[test]
fn a_reload_names_the_entry_that_a_nested_removal_puts_back() {
    let entry = |nested: Vec<Node>| Node {
        children: nested,
        ..location("a", "one")
    };
    let cwd = || node("cwd", vec![json!("/one")], vec![]);
    let opened = section("plugins", vec![entry(vec![cwd()]), location("b", "one")]);
    for destination in [SESSION, PERMANENT] {
        let mut editor = Editor::open(refreshed(opened.clone()), "plugins");
        let list = editor.view.clone();
        editor.choose_all(&["entry:0", "children", "entry:0", "remove"]);
        editor.approve();
        editor.back(&list);
        editor.choose_all(&["entry:1", "edit"]);
        editor.submit(json!({"prop:location": "mine"}));
        editor.back(&list);
        editor.choose("save");
        // Another client removes the entry around the nested value from client 1.
        let shorter = section("plugins", vec![location("b", "one")]);
        editor.state = layers(shorter, opened.clone(), opened.clone());
        editor.state.revision = "newer".into();
        let values = json!({"destination": destination});
        editor.try_submit(values.clone()).unwrap_err();
        editor.act("reload", values.clone());
        editor.approve();
        editor.submit(values);
        assert_eq!(
            editor.view["description"],
            escape_literal("plugins / a, client 1: not set")
        );
        editor.approve();
        editor.written();
        let mut layers: Vec<_> = editor.state.clients.values().collect();
        if destination == PERMANENT {
            layers.push(&editor.state.saved);
        }
        for nodes in layers {
            let found = |name: &str| nodes[0].children.iter().find(|child| child.name == name);
            assert_eq!(found("a"), Some(&entry(vec![])));
            assert_eq!(found("b"), Some(&location("b", "mine")));
        }
    }
}

#[test]
fn hooks_can_be_disabled() {
    let hook = node(
        "after_new_pane",
        vec![json!("notify")],
        vec![leaf("background")],
    );
    let state = snapshot(section("hooks", vec![hook, leaf("after_new_tab")]));
    let mut editor = Editor::open(state, "hooks");
    editor.choose_all(&["entry:0", "disable", "save"]);
    editor.apply(SESSION);
    let patches = &editor.written().patches;
    let path = |patch: &Patch| patch.path.len() == 2 && patch.path[1] == "after_new_pane";
    assert!(patches.iter().all(path), "{patches:?}");
    assert_eq!(
        patches[0].node,
        Some(node("after_new_pane", vec![json!("")], vec![]))
    );
    let mut editor = Editor::open(
        snapshot(section("plugins", vec![location("a", "one")])),
        "plugins",
    );
    editor.choose("entry:0");
    assert!(!editor.search("").contains(&"disable".into()));
}

#[test]
fn removed_entries_fail_instead_of_changing_their_neighbor() {
    let state = snapshot(section(
        "plugins",
        vec![location("a", "one"), location("b", "two")],
    ));
    let mut editor = Editor::open(state, "plugins");
    editor.choose("entry:0");
    let menu = editor.view.clone();
    editor.choose("edit");
    let form = editor.view.clone();
    editor.view = menu;
    editor.found.clear();
    editor.choose("remove");
    editor.approve();
    editor.view = form;
    editor.try_submit(json!({"name": "a"})).unwrap_err();
    editor
        .try_submit(json!({"prop:location": "changed"}))
        .unwrap_err();
}

#[test]
fn sections_explain_themselves_in_lists_and_forms() {
    for name in [
        "keybinds",
        "env",
        "plugins",
        "load_plugins",
        "overlay_tab_plugins",
        "hooks",
        "context_menu",
        "ui",
    ] {
        let state = snapshot(section(name, vec![leaf("example")]));
        let mut editor = Editor::open(state, name);
        let help = section_help(name);
        assert!(!help.is_empty());
        for step in ["", "entry:0", "edit"] {
            if !step.is_empty() {
                editor.choose(step);
            }
            assert_eq!(editor.view["description"], help, "{name} {step}");
        }
    }
}

#[test]
fn reapplied_sections_keep_entries_that_another_client_added() {
    let tabs = |entries: &[(&str, &str)]| {
        section(
            "overlay_tab_plugins",
            entries
                .iter()
                .map(|(name, value)| location(name, value))
                .collect(),
        )
    };
    for (destination, newer) in [
        (SESSION, false),
        (SESSION, true),
        (PERMANENT, false),
        (PERMANENT, true),
    ] {
        let state = snapshot(tabs(&[("a", "1"), ("b", "1")]));
        let mut editor = Editor::open(state, "overlay_tab_plugins");
        editor.choose_all(&["entry:0", "edit"]);
        editor.submit(json!({"prop:location": "mine"}));
        editor.choose("save");
        let theirs = if newer { "theirs" } else { "1" };
        let fresh = snapshot(tabs(&[("a", theirs), ("b", "1"), ("c", "1")]));
        editor.state = fresh;
        editor.state.revision = "fresh".into();
        let values = json!({"destination": destination});
        editor.try_submit(values.clone()).unwrap_err();
        editor.act("reload", values.clone());
        editor.approve();
        editor.submit(values);
        if newer {
            assert!(editor.writes.is_empty());
            let description = editor.view["description"].as_str().unwrap();
            assert!(
                description.contains(&escape_literal("overlay_tab_plugins / a, client 1")),
                "{description}"
            );
            editor.approve();
        }
        assert_eq!(editor.written().revision, "fresh");
        let names = |nodes: &[Node]| {
            let children = nodes[0].children.iter();
            children
                .map(|node| (node.name.clone(), node.properties["location"].clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(&editor.state.clients["1"]),
            [("a", "mine"), ("b", "1"), ("c", "1")]
                .map(|(name, value)| (name.to_owned(), json!(value)))
        );
    }
}

#[test]
fn a_long_replacement_fits_without_clipping() {
    let long = "x".repeat(5_000);
    let entry = Replacement {
        layer: Layer::Saved,
        path: vec!["plugins".into(), "alias".into()],
        current: vec![location("alias", &long)],
        effective: None,
        section: false,
    };
    assert!(replaced_values(&[entry]).unwrap().ends_with(&long));
}

#[test]
fn oversized_replacement_reviews_refuse_the_write() {
    let plugins = |value: &str| {
        let children = (0..30).map(|index| location(&format!("p{index:02}"), value));
        section("plugins", children.collect())
    };
    let long = "*".repeat(5_000);
    let state = layers(plugins("one"), plugins(&long), plugins("one"));
    let mut editor = Editor::open(state, "plugins");
    editor.choose("reset");
    editor.preview = Some(layers(plugins("one"), plugins("one"), plugins("one")));
    let error = editor
        .try_submit(json!({"destination": SESSION}))
        .unwrap_err();
    assert!(error.contains("Apply smaller changes"), "{error}");
    assert!(editor.writes.is_empty());
}

#[test]
fn current_values_numbers_repeated_actions_in_each_layer() {
    let actions = ["1", "2"].map(|n| node("WriteChars", vec![json!(n)], vec![]));
    let menu = section("context_menu", vec![section("First", actions.to_vec())]);
    let mut editor = Editor::open(snapshot(menu), "context_menu");
    editor.choose_all(&["entry:0", "children", "entry:1", "state"]);
    let text = editor.view["text"].as_str().unwrap();
    assert_eq!(
        text.matches(&escape_literal(r#"1. ["1"]; 2. ["2"]"#))
            .count(),
        2,
        "{text}"
    );
}

#[test]
fn nested_reset_warns_and_leaves_the_draft_available_on_back() {
    let plugins = section(
        "plugins",
        vec![location("a", "old"), location("b", "other")],
    );
    let mut editor = Editor::open(snapshot(plugins), "plugins");
    let list = editor.view.clone();
    editor.choose_all(&["entry:0", "edit"]);
    editor.submit(json!({"prop:location": "mine"}));
    editor.back(&list);
    editor.choose_all(&["entry:1", "children", "reset"]);
    assert_eq!(editor.view["title"], escape_literal("Reset plugins / b"));
    assert!(editor.view["description"]
        .as_str()
        .unwrap()
        .contains("discards other draft edits"));
    editor.back(&list);
    editor.choose("save");
    editor.apply(SESSION);
    assert_eq!(
        editor.written().patches[0]
            .node
            .as_ref()
            .unwrap()
            .properties["location"],
        "mine"
    );
}

/// A plugin alias with a nested working directory.
fn alias(location: &str, cwd: &str) -> Node {
    Node {
        children: vec![node("cwd", vec![json!(cwd)], vec![])],
        ..self::location("a", location)
    }
}

/// Change the working directory of the only alias to `/new` and open the commit form.
fn edit_alias(editor: &mut Editor) {
    editor.choose("entry:0");
    editor.choose("children");
    editor.choose("entry:0");
    editor.choose("edit");
    editor.submit(json!({"name": "cwd", "arg:0": "/new"}));
    editor.choose("save");
}

#[test]
fn a_value_that_the_host_respells_is_saved_without_a_question() {
    let plugins = |cwd: &str| section("plugins", vec![alias("x", cwd)]);
    let respell: fn(&mut Node) = |section| {
        let cwd = &mut section.children[0].children[0].arguments[0];
        if cwd == "/new" {
            *cwd = json!("/NEW");
        }
    };
    for (destination, theirs) in [(SESSION, "/old"), (PERMANENT, "/old"), (PERMANENT, "/else")] {
        let state = layers(plugins("/old"), plugins(theirs), plugins("/old"));
        let mut editor = Editor::open(state, "plugins");
        editor.respell = respell;
        edit_alias(&mut editor);
        editor.apply(destination);
        assert_eq!(editor.view["type"], "complete", "{}", editor.view);
        // The second request shows how the host stores the draft.
        assert_eq!(editor.previews.len(), 2);
        let form = &editor.previews[1];
        assert_eq!(form.destination, Destination::Session);
        assert_eq!(form.patches, [set(&["plugins"], Some(plugins("/new")))]);
        assert_eq!(
            editor.written().patches,
            [set(
                &["plugins", "a", "cwd"],
                Some(node("cwd", vec![json!("/new")], vec![]))
            )]
        );
        assert_eq!(editor.state.clients["2"], [plugins("/NEW")]);
    }
}

#[test]
fn an_edit_that_the_host_refuses_is_tried_as_a_whole_entry_and_section() {
    let plugins = |cwd: &str| section("plugins", vec![alias("x", cwd)]);
    let state = layers(plugins("/old"), plugins("/old"), plugins("/old"));
    let open = |refusals: &[&str]| {
        let mut editor = Editor::open(state.clone(), "plugins");
        edit_alias(&mut editor);
        editor.refusals = refusals.iter().map(|&text| text.to_owned()).collect();
        editor
    };
    for (refusals, path) in [
        (&["1"][..], &["plugins", "a"][..]),
        (&["1", "2"], &["plugins"]),
    ] {
        let mut editor = open(refusals);
        editor.apply(PERMANENT);
        assert_eq!(editor.view["type"], "complete", "{}", editor.view);
        assert_eq!(editor.written().patches[0].path, path);
        assert_eq!(editor.state.saved, [plugins("/new")]);
    }
    let mut editor = open(&["1", "2", "3"]);
    let form = editor.view.clone();
    let error = editor.try_submit(json!({"destination": PERMANENT}));
    assert_eq!(error.unwrap_err(), "3");
    assert_eq!(editor.view, form);
    assert!(editor.writes.is_empty());
}
