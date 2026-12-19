use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use serde_json::{json, Value};
use yinz_steel::Runtime;

use crate::tests::{plugin_with_replies, Host};

pub(super) struct Palette {
    pub(super) runtime: Runtime,
    pub(super) host: Arc<Mutex<Host>>,
    pub(super) scope: Value,
    pub(super) roots: Vec<Value>,
    context: Value,
}

impl Palette {
    pub(super) fn for_plugin(tag: &str, replies: BTreeMap<String, Value>) -> Self {
        let (runtime, host) = plugin_with_replies(tag, json!({}), replies);
        let registration = host
            .lock()
            .unwrap()
            .commands
            .iter()
            .find_map(|command| {
                let value = &command["CommandPalette"];
                (value["type"] == "register").then(|| value["registration"].clone())
            })
            .unwrap();
        let mut result = Self {
            runtime,
            host,
            roots: vec![],
            scope: json!({"registration": registration, "opening": 1, "view": 0, "revision": 1}),
            context: json!({"clientId": 1, "paneId": {"Terminal": 4}, "tabId": 7, "currentProject": null}),
        };
        result.roots = result.discover(Value::Null, "");
        result
    }

    pub(super) fn stub(&self, name: &str, value: Value) {
        self.host.lock().unwrap().replies.insert(name.into(), value);
    }

    fn reply(&self) -> Result<Value, String> {
        let host = self.host.lock().unwrap();
        let reply = host
            .commands
            .iter()
            .rev()
            .find_map(|command| {
                let value = &command["CommandPalette"];
                (value["type"] == "reply").then_some(&value["result"])
            })
            .unwrap();
        match reply.get("Err") {
            Some(error) => Err(error.as_str().unwrap().to_owned()),
            None => Ok(reply["Ok"].clone()),
        }
    }

    fn send(&mut self, mut message: Value) {
        self.scope["revision"] = json!(self.scope["revision"].as_u64().unwrap() + 1);
        message["scope"] = self.scope.clone();
        message["context"] = self.context.clone();
        self.runtime.palette(message).unwrap();
    }

    pub(super) fn discover(&mut self, source: Value, query: &str) -> Vec<Value> {
        self.send(json!({"type": "discover", "source": source, "query": query}));
        let reply = self.reply().unwrap();
        assert_eq!(reply["type"], "actions");
        reply["actions"].as_array().unwrap().clone()
    }

    pub(super) fn execute(&mut self, handle: Value, values: Value) -> Result<Value, String> {
        self.send(json!({"type": "execute", "handle": handle, "values": values}));
        let result = self.reply()?;
        if result["type"] == "view" {
            self.scope["view"] = json!(self.scope["view"].as_u64().unwrap() + 1);
        }
        Ok(result)
    }

    pub(super) fn root(&self, id: &str) -> Value {
        self.roots.iter().find(|action| action["id"] == id).unwrap()["handle"].clone()
    }
}
