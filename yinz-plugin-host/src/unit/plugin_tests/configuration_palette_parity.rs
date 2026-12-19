//! Replay the original configuration-palette recording against the Rust plugin.
use super::{reference_trace::Scenario, steel_builtin_parity::Reference};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use yinz_builtins::configuration_palette::ConfigurationPalette;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    Actor, TypedReply,
};
use yinz_types::text::escape_literal;

const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};

/// The registration and callback tokens of the recording, with those of the Rust plugin.
#[derive(Default)]
struct Tokens(BTreeMap<String, String>);

impl Tokens {
    /// The original numbered a view's own callback before its actions, and the Rust SDK
    /// numbers it after them.
    fn learn(&mut self, palette: &Value) {
        let content = palette.pointer("/result/Ok").unwrap_or(&Value::Null);
        let content = content.get("view").unwrap_or(content);
        let actions = content["actions"].as_array().into_iter().flatten();
        let own = [
            &palette["registration"],
            &content["source"],
            &content["handle"],
        ];
        for token in actions.map(|action| &action["handle"]).chain(own) {
            if let Some(token) = token.as_str() {
                let next = format!("palette:{}", self.0.len() + 1);
                self.0.entry(token.into()).or_insert(next);
            }
        }
    }

    /// The original sent display text as it is, and the Rust plugin sends it as Markdown.
    fn translate(&self, value: &mut Value) {
        match value {
            Value::Object(fields) => {
                for (name, value) in fields {
                    match (name.as_str(), value.as_str()) {
                        ("registration" | "handle" | "source", Some(token)) => {
                            *value = json!(self.0[token]);
                        },
                        ("label" | "title" | "submitLabel", Some(text)) => {
                            *value = json!(escape_literal(text));
                        },
                        _ => self.translate(value),
                    }
                }
            },
            Value::Array(values) => values.iter_mut().for_each(|value| self.translate(value)),
            _ => {},
        }
    }
}

struct Replay {
    recording: Reference,
    plugin: Harness<ConfigurationPalette>,
    snapshot: Value,
    tokens: Tokens,
    revision: u64,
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
        let mut replay = Self {
            recording,
            plugin: Harness::start(ConfigurationPalette, parent()).unwrap(),
            snapshot,
            tokens: Tokens::default(),
            revision: 0,
        };
        replay.expect_recorded_commands();
        replay.plugin.load(CLIENT, BTreeMap::new(), false).unwrap();
        replay.plugin.verify().unwrap();
        replay
    }

    /// Script the recorded commands, in order, as the only ones the plugin may send.
    /// Returns the recorded palette reply.
    fn expect_recorded_commands(&mut self) -> Value {
        let mut result = Value::Null;
        for (mut command, client) in std::mem::take(&mut self.recording.commands) {
            assert_eq!(client, CLIENT.id);
            if command.get("Subscribe").is_some() {
                let command = serde_json::from_value(command).unwrap();
                self.plugin.expect(command, TypedReply::Unit(())).unwrap();
                continue;
            }
            let reply = if let Some(palette) = command.get_mut("CommandPalette") {
                result = palette["result"]["Ok"].clone();
                self.tokens.learn(palette);
                self.tokens.translate(palette);
                Value::Null
            } else {
                self.snapshot.clone()
            };
            // Decoding fills in the fields that the recording leaves out.
            let command = serde_json::from_value(command).unwrap();
            let command = yinz_plugin_sdk::protocol::encode_command(command).unwrap();
            self.plugin.expect_raw(command, Ok(reply));
        }
        result
    }

    /// Send one palette message to both, and return the recorded reply.
    fn send(&mut self, view: u64, mut message: Value) -> Value {
        self.revision += 1;
        message["scope"] =
            json!({"registration":"1","opening":1,"view":view,"revision":self.revision});
        message["context"] =
            json!({"clientId":1,"paneId":{"Terminal":4},"tabId":7,"currentProject":null});
        self.recording.step(json!({"palette":message}), 0);
        let reply = self.expect_recorded_commands();
        self.tokens.translate(&mut message);
        let message = serde_json::from_value(message).unwrap();
        self.plugin.palette(CLIENT, message).unwrap();
        self.plugin.verify().unwrap();
        reply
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
    let root = replay.send(0, json!({"type":"discover","source":null,"query":""}));
    let handle = &root["actions"][0]["handle"];
    let submenu = replay.send(0, json!({"type":"execute","handle":handle,"values":null}));
    let source = &submenu["view"]["source"];
    let found = replay.send(
        1,
        json!({"type":"discover","source":source,"query":"mouse_mode"}),
    );
    let handle = &found["actions"][0]["handle"];
    let form = replay.send(1, json!({"type":"execute","handle":handle,"values":null}));
    let handle = &form["view"]["handle"];
    let done = replay.send(
        2,
        json!({"type":"execute","handle":handle,"values":{"value":"Disabled","destination":"Apply to session"}}),
    );
    assert_eq!(done["type"], "complete");
}
