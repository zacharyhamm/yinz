use yinz_plugin_sdk::{
    json,
    types::data::{MessageToPlugin, PipeSource},
    Capabilities, Host, Json, PipeMessage, Plugin, PluginCommand as C,
};

fn output(h: &mut Host<'_>, pipe: String, text: String) {
    h.command(C::CliPipeOutput(pipe.clone(), text)).unwrap();
    h.command(C::UnblockCliPipeInput(pipe)).unwrap();
}

#[derive(Default)]
pub struct Caller {
    received: String,
    pending: std::collections::BTreeSet<String>,
}
impl Plugin for Caller {
    const CAPABILITIES: Capabilities = Capabilities {
        pipe: true,
        ..Capabilities::NONE
    };
    fn pipe(&mut self, msg: PipeMessage, h: &mut Host<'_>) -> bool {
        match msg.source {
            PipeSource::Cli(pipe)
                if msg.name == "echo" && msg.payload.as_deref().is_some_and(|s| !s.is_empty()) =>
            {
                h.command(C::BlockCliPipeInput(pipe.clone())).unwrap();
                let payload = json!({"id":pipe,"value":msg.payload});
                self.pending.insert(pipe);
                h.command(C::MessageToPlugin(MessageToPlugin {
                    plugin_url: Some("service".into()),
                    message_name: "echo".into(),
                    message_payload: Some(payload.to_string()),
                    ..Default::default()
                }))
                .unwrap();
            },
            PipeSource::Plugin(service) if msg.name == "reply" => {
                let payload: Json = msg.payload.unwrap().parse().unwrap();
                let id = payload["id"].as_str().unwrap();
                if self.pending.remove(id) {
                    let mut reply = payload["reply"].clone();
                    if reply.to_string().len() > 32768 {
                        reply = json!({"Err":"reply exceeds 32 KiB"});
                    }
                    output(
                        h,
                        id.into(),
                        json!({"caller":h.context().plugin.id,"service":service,"reply":reply})
                            .to_string(),
                    );
                }
            },
            PipeSource::Cli(pipe) => {
                if msg.name == "send" {
                    for (name, op, args) in [
                        (
                            "store_mutate",
                            "project_remember",
                            json!({"name":"intruder","root":"/intruder"}),
                        ),
                        ("store_mutate", "project_forget", json!({"name":"work"})),
                        ("store_query", "project_list", json!({})),
                    ] {
                        h.command(C::MessageToPlugin(MessageToPlugin {
                            plugin_url: Some("yinz:project-store".into()),
                            plugin_config: [("shared".into(), "true".into())].into(),
                            message_name: name.into(),
                            message_payload: Some(
                                json!({"op":op,"args":args,"structured_reply":true}).to_string(),
                            ),
                            ..Default::default()
                        }))
                        .unwrap();
                    }
                }
                output(h, pipe, self.received.clone());
            },
            PipeSource::Plugin(_) => self.received.push_str(&format!("{} ", msg.name)),
            _ => {},
        }
        false
    }
}

pub struct Service;
impl Plugin for Service {
    const CAPABILITIES: Capabilities = Caller::CAPABILITIES;
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        h.raw_json(json!({"DataDefineEntity":{"namespace":null,"allow_destructive":false,"def":{"name":"rpc_rows","version":1,"attrs":[{"name":"value","kind":"Text","required":true,"indexed":false,"full_text":false,"unique":false,"default":null}]}}})).unwrap();
    }
    fn pipe(&mut self, msg: PipeMessage, h: &mut Host<'_>) -> bool {
        let PipeSource::Plugin(source) = msg.source else {
            return false;
        };
        if msg.name != "echo" {
            return false;
        }
        let call: Json = msg.payload.unwrap().parse().unwrap();
        let reply = match call["value"].as_str().unwrap() {
            "fail" => json!({"Err":"fixture RPC failure"}),
            "large" => json!({"Ok":"x".repeat(32769)}),
            value => {
                if value != "read" {
                    h.raw_json(json!({"DataApply":{"namespace":null,"mutations":[{"Put":{"entity":"rpc_rows","uid":"last","values":[["value",{"Text":value}]],"expect_rev":0}}]}})).unwrap();
                }
                let rows=h.raw_json(json!({"DataFetch":{"request":{"namespace":null,"entity":"rpc_rows","filter":null,"search":null,"sort":[],"select":["value"],"limit":10,"offset":0,"after_id":null}}})).unwrap();
                json!({"Ok":{"echo":value,"source":source,"rows":rows["rows"]}})
            },
        };
        h.command(C::MessageToPlugin(MessageToPlugin {
            destination_plugin_id: Some(source),
            message_name: "reply".into(),
            message_payload: Some(json!({"id":call["id"],"reply":reply}).to_string()),
            ..Default::default()
        }))
        .unwrap();
        false
    }
}

pub struct Recipient<const PANE: bool>(pub String);
impl<const PANE: bool> Plugin for Recipient<PANE> {
    const CAPABILITIES: Capabilities = Capabilities {
        pipe: true,
        render: PANE,
        ..Capabilities::NONE
    };
    fn pipe(&mut self, msg: PipeMessage, h: &mut Host<'_>) -> bool {
        if let PipeSource::Cli(pipe) = msg.source
            && let Some(payload) = msg.payload
        {
            let id = h.context().plugin.id;
            h.command(C::CliPipeOutput(
                pipe,
                format!("ANSWER {id} {} {payload}", self.0),
            ))
            .unwrap();
        }
        false
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        format!("RECIPIENT PANE {}", self.0)
    }
}

#[derive(Default)]
pub struct Owner {
    container: Json,
    replaced: bool,
}
impl Plugin for Owner {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        let own = h.context().plugin.id;
        self.container=h.raw_json(json!({"CreateMultipane":{
            "children":[{"Existing":{"Plugin":own}},{"Terminal":{"path":"multipane-command"}}],
            "placement":{"kind":"Dismissible","coordinates":{"x":{"Fixed":3},"y":{"Fixed":3},"width":{"Fixed":90},"height":{"Fixed":18}}},
            "split":{"direction":"LeftRight","ratio":5000},"focus":0
        }})).unwrap();
        h.raw_json(json!({"Subscribe":["Key"]})).unwrap();
        h.request_render();
    }
    fn update(&mut self, event: yinz_plugin_sdk::Event, h: &mut Host<'_>) -> bool {
        if json!(event)["Key"]["bare_key"]["Char"] == "u" {
            h.raw_json(json!({"ReplaceMultipaneChild":{"id":self.container["id"],"slot":1,"child":{"Plugin":{"url":"child","configuration":{}}}}})).unwrap();
            self.replaced = true;
        }
        self.replaced
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        if self.replaced {
            "OWNER AFTER CHILD"
        } else {
            "COMPOSITION OWNER"
        }
        .into()
    }
}

#[derive(Default)]
pub struct PipePane {
    payload: String,
    keys: usize,
}
impl Plugin for PipePane {
    const CAPABILITIES: Capabilities = Recipient::<true>::CAPABILITIES;
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        h.command(C::Subscribe(
            [yinz_plugin_sdk::types::data::EventType::Key].into(),
        ))
        .unwrap();
    }
    fn update(&mut self, event: yinz_plugin_sdk::Event, _: &mut Host<'_>) -> bool {
        if matches!(event, yinz_plugin_sdk::Event::Key(_)) {
            self.keys += 1;
            true
        } else {
            false
        }
    }
    fn pipe(&mut self, msg: PipeMessage, h: &mut Host<'_>) -> bool {
        let PipeSource::Cli(pipe) = msg.source else {
            return false;
        };
        let text = match msg.payload {
            Some(body) if body.trim() == "close" => {
                h.command(C::BlockCliPipeInput(pipe.clone())).unwrap();
                output(h, pipe, "response\n".into());
                h.command(C::CloseSelf).unwrap();
                return true;
            },
            Some(body) if body == "identity" => h.context().plugin.id.to_string(),
            Some(body) => {
                self.payload = body;
                "input\n".into()
            },
            None => "eof\n".into(),
        };
        h.command(C::CliPipeOutput(pipe, text)).unwrap();
        true
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        format!("PIPE PAYLOAD: {} KEYS: {}", self.payload, self.keys)
    }
}

pub struct Watch(pub String);
impl Plugin for Watch {
    const CAPABILITIES: Capabilities = Recipient::<true>::CAPABILITIES;
    fn pipe(&mut self, msg: PipeMessage, _: &mut Host<'_>) -> bool {
        if let Some(body) = msg.payload {
            self.0 = body;
        }
        true
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        self.0.clone()
    }
}

pub struct Guard(pub bool);
impl Plugin for Guard {
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        h.raw_json(json!({"SetQuitNotice":{"notice":"the fixture is still working","guard":true}}))
            .unwrap();
        h.raw_json(json!({"Subscribe":["TabUpdate"]})).unwrap();
    }
    fn update(&mut self, event: yinz_plugin_sdk::Event, h: &mut Host<'_>) -> bool {
        if !self.0 && matches!(event,yinz_plugin_sdk::Event::TabUpdate(tabs) if !tabs.is_empty()) {
            self.0 = true;
            h.raw_json(json!({"RenameTabWithId":[0,"Guard ready"]}))
                .unwrap();
        }
        false
    }
}

#[derive(Default)]
pub struct Probe {
    config: std::collections::BTreeMap<String, String>,
    presses: usize,
    tabs: Option<usize>,
}
impl Plugin for Probe {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, config: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        self.config = config;
        h.raw_json(json!({"Subscribe":["Key","TabUpdate"]}))
            .unwrap();
        h.command(C::SetSelectable(true)).unwrap();
    }
    fn update(&mut self, event: yinz_plugin_sdk::Event, h: &mut Host<'_>) -> bool {
        use yinz_plugin_sdk::{types::data::BareKey, Event};
        match event {
            Event::TabUpdate(tabs) => self.tabs = Some(tabs.len()),
            Event::Key(key) => {
                self.presses += 1;
                match key.bare_key {
                    BareKey::Char('t') => {
                        h.raw_json(json!({"OpenTerminal":{"path":"/tmp/scheme-fixture-cwd","line_number":null,"cwd":null}})).unwrap();
                    },
                    BareKey::Char(c @ ('s' | 'h')) => {
                        let hooks = c == 'h';
                        // The mock screen deliberately revokes this reservation.
                        if let Err(error)=h.raw_json(json!({"SpawnAgent":{"spec":{"kind":"claude","prompt":"fix it","allow_outside_worktree":true,"hooks":hooks},"cwd":"/host","name":hooks.then_some("fixer")}})){h.log(&error.to_string());}
                    },
                    _ => {},
                }
            },
            _ => return false,
        }
        true
    }
    fn render(&mut self, rows: usize, cols: usize, _: &mut Host<'_>) -> String {
        let greeting = self.config.get("greeting").map_or("hello", String::as_str);
        let payload = self.config.get("payload").map_or("nil", String::as_str);
        format!(
            "{greeting} from SDK | {rows}x{cols} | presses {} | tabs {} | payload {payload}",
            self.presses,
            json!(self.tabs)
        )
    }
}
