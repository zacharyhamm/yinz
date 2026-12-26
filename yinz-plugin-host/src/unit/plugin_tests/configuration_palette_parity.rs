//! Go through the original configuration-palette recording with the Rust plugin.
//!
//! The pages were designed again, so their views and texts are its own. What has to stay is what
//! the user can do: find a setting, change it, and get the same write to the configuration.
use super::{builtin_reference::Reference, reference_trace::Scenario};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use yinz_builtins::configuration_palette::ConfigurationPalette;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    Actor, PluginCommand,
};

const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};

struct Replay {
    recording: Reference,
    plugin: Harness<ConfigurationPalette>,
    revision: u64,
}

/// What one side did in a step.
#[derive(Debug, PartialEq)]
struct Step {
    reply: Value,
    /// Whether it read the configuration.
    inspected: bool,
    checked_revision: bool,
    edits: Vec<Value>,
}

impl Step {
    fn new(commands: impl IntoIterator<Item = Value>) -> Self {
        let mut step = Self {
            reply: Value::Null,
            inspected: false,
            checked_revision: false,
            edits: vec![],
        };
        for command in commands {
            if let Some(palette) = command.get("CommandPalette") {
                step.reply = palette["result"]["Ok"].clone();
            } else if let Some(edit) = command.get("EditConfiguration") {
                // Fills in the fields that the recording leaves out.
                let edit: PluginCommand =
                    serde_json::from_value(json!({ "EditConfiguration": edit })).unwrap();
                step.edits.push(json!(edit));
            } else {
                step.inspected |= command.get("InspectConfiguration").is_some();
                step.checked_revision |= command == "GetConfigurationRevision";
            }
        }
        step
    }

    fn row(&self) -> &Value {
        let actions = self.reply["actions"].as_array().unwrap();
        assert_eq!(actions.len(), 1, "{}", self.reply);
        &actions[0]
    }
}

impl Replay {
    fn new(snapshot: Value) -> Self {
        let replies = BTreeMap::from([
            (
                "GetPluginIds".into(),
                json!({"plugin_id":0,"client_id":1,"max_session_name_bytes":80}),
            ),
            ("GetPaneInfo".into(), Value::Null),
            ("InspectConfiguration".into(), snapshot.clone()),
            ("EditConfiguration".into(), snapshot.clone()),
        ]);
        let mut recording = Reference::new(
            "configuration-palette",
            json!({}),
            Arc::new(Mutex::new(replies)),
        );
        recording.step(json!({"load":{}}), 0);
        recording.commands.clear();
        let mut plugin = Harness::start(ConfigurationPalette, parent()).unwrap();
        plugin.respond_with(move |command| match command {
            PluginCommand::GetConfigurationRevision => Ok(snapshot["revision"].clone()),
            PluginCommand::InspectConfiguration(_) | PluginCommand::EditConfiguration(_) => {
                Ok(snapshot.clone())
            },
            _ => Ok(Value::Null),
        });
        let loaded = plugin.load(CLIENT, BTreeMap::new(), false).unwrap();
        loaded.value.unwrap();
        Self {
            recording,
            plugin,
            revision: 0,
        }
    }

    /// Send a message to both. The handles are those of the last replies, in the same order.
    fn send(&mut self, view: u64, message: Value, handles: [&Value; 2]) -> [Step; 2] {
        self.revision += 1;
        let context = json!({"clientId":1,"paneId":{"Terminal":4},"tabId":7,"currentProject":null});
        let [recorded, sent] =
            [("1", handles[0]), ("palette:1", handles[1])].map(|(registration, handle)| {
                let mut message = message.clone();
                message["scope"] = json!({"registration":registration,"opening":1,"view":view,
                    "revision":self.revision});
                message["context"] = context.clone();
                let field = match message["type"].as_str() {
                    Some("discover") => "source",
                    _ => "handle",
                };
                message[field] = handle.clone();
                message
            });
        self.recording.step(json!({ "palette": recorded }), 0);
        let recorded = std::mem::take(&mut self.recording.commands);
        let recorded = recorded.into_iter().map(|(command, client)| {
            assert_eq!(client, CLIENT.id);
            command
        });
        let before = self.plugin.commands().len();
        let sent = serde_json::from_value(sent).unwrap();
        let finished = self.plugin.palette(CLIENT, sent).unwrap();
        finished.value.unwrap();
        let commands = self.plugin.commands()[before..].iter();
        [
            Step::new(recorded),
            Step::new(commands.map(|command| command.call.command.clone())),
        ]
    }

    fn discover(&mut self, view: u64, query: &str, sources: [&Value; 2]) -> [Step; 2] {
        self.send(view, json!({"type":"discover","query":query}), sources)
    }

    fn execute(&mut self, view: u64, values: Value, handles: [&Value; 2]) -> [Step; 2] {
        self.send(view, json!({"type":"execute","values":values}), handles)
    }
}

#[test]
fn configuration_palette_deno_rust_parity() {
    // The fixture keeps the name it was recorded under.
    let _scenario = Scenario::new("configuration_palette_deno_steel_runtime_parity");
    let setting = json!({"name":"mouse_mode","arguments":[true],"properties":{},"children":[]});
    let mut replay = Replay::new(json!({
        "action_properties":{},"action_children":{},"section_timing":{},"sections":[],"templates":{},
        "revision":"revision-one","notice":"Applied to this session","overrides":[],"actions":[],
        "catalog":[{"name":"mouse_mode","label":"mouse mode","kind":"boolean","choices":["Enabled","Disabled"],"minimum":null,"maximum":null,"help":"Mouse","timing":"Applies to this session"}],
        "saved":[setting],"clients":{"1":[setting]},
    }));
    let [old, new] = replay.discover(0, "", [&Value::Null; 2]);
    assert_eq!(new.row()["id"], old.row()["id"]);
    let handles = [&old.row()["handle"], &new.row()["handle"]];
    let [old, new] = replay.execute(0, Value::Null, handles);
    assert_eq!(new.reply["view"]["title"], old.reply["view"]["title"]);
    // The new page has its initial rows already and searches that inspection.
    assert!(new.inspected);
    let sources = [&old.reply["view"]["source"], &new.reply["view"]["source"]];
    let [old, new] = replay.discover(1, "mouse_mode", sources);
    assert!(old.inspected && !new.inspected);
    assert_eq!(new.row()["id"], old.row()["id"]);
    let handles = [&old.row()["handle"], &new.row()["handle"]];
    let [old, new] = replay.execute(1, Value::Null, handles);
    assert!(old.inspected && new.checked_revision && !new.inspected);
    let current = |step: &Step| {
        let field = &step.reply["view"]["fields"][0];
        ["type", "id", "initialValue"].map(|part| field[part].clone())
    };
    assert_eq!(current(&new), current(&old));
    // The original asked for the destination in the form. Now this is its first button.
    assert_eq!(new.reply["view"]["submitLabel"], "Apply to this session");
    let handles = [&old.reply["view"]["handle"], &new.reply["view"]["handle"]];
    let values = json!({"value":"Disabled","destination":"Apply to session"});
    let [old, new] = replay.execute(2, values, handles);
    assert_eq!(old.edits.len(), 1);
    assert_eq!(new.edits, old.edits);
    assert_eq!(old.reply["type"], "complete");
    // It goes back to the list now, and still says what it did.
    assert_eq!(new.reply["type"], "return");
    assert_eq!(new.reply["to"], 1);
    assert!(!new.reply["notification"].as_str().unwrap().is_empty());
}
