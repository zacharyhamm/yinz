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
    fn load(&mut self, config: std::collections::BTreeMap<String, String>, _: &mut Host<'_>) {
        if let Some(path) = std::env::args().nth(3) {
            std::fs::write(path, &self.0).unwrap();
        }
        if let Some(greeting) = config.get("greeting") {
            self.0.push(' ');
            self.0.push_str(greeting);
        }
    }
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

/// Registers `pr.open`. A key takes the client that pressed it to the second tab. The payload of
/// a call selects its answer: `fail` fails, `pid` is the process ID, `hold` waits for a call with
/// the payload `release`, which is answered first, and `held` says whether one is waiting. `relay`
/// calls `pr.open` as a plugin and answers with the result it gets. Any other call is answered
/// with the plugin's ID.
#[derive(Default)]
pub struct NamedCommand {
    held: Option<String>,
    relayed: Option<String>,
}
impl Plugin for NamedCommand {
    const CAPABILITIES: Capabilities = Recipient::<false>::CAPABILITIES;
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        h.command(C::SetCommands(vec![
            yinz_plugin_sdk::types::plugin_commands::CommandInfo {
                name: "pr.open".into(),
                description: "Opens the pull request. Payload: {}".into(),
            },
        ]))
        .unwrap();
        h.command(C::Subscribe(
            [yinz_plugin_sdk::types::data::EventType::CustomMessage].into(),
        ))
        .unwrap();
    }
    fn update(&mut self, event: yinz_plugin_sdk::Event, h: &mut Host<'_>) -> bool {
        if let yinz_plugin_sdk::Event::CustomMessage(name, body) = event
            && name == "command-result"
        {
            let call = self.relayed.take().unwrap();
            h.command(C::ReplyToCall {
                call,
                result: Ok(body),
            })
            .unwrap();
        }
        false
    }
    fn pipe(&mut self, msg: PipeMessage, h: &mut Host<'_>) -> bool {
        assert!(msg.name != "pr.open" || msg.is_private);
        match msg.source {
            PipeSource::Keybind if msg.name == "pr.open" => {
                assert_eq!(msg.payload.as_deref(), Some("{}"));
                h.raw_json(json!({"SwitchTabTo":2})).unwrap();
            },
            PipeSource::Cli(_) | PipeSource::Plugin(_) => {
                let Some(call) = msg.call else {
                    return false;
                };
                let mut reply = |call, result| {
                    h.command(C::ReplyToCall { call, result }).unwrap();
                };
                match msg.payload.as_deref() {
                    Some("fail") => reply(call, Err("no such request".into())),
                    Some("pid") => reply(call, Ok(std::process::id().to_string())),
                    Some("held") => reply(call, Ok(self.held.is_some().to_string())),
                    Some("hold") => self.held = Some(call),
                    Some("relay") => {
                        self.relayed = Some(call);
                        h.command(C::CallCommand {
                            id: "relayed".into(),
                            name: "pr.open".into(),
                            payload: None,
                        })
                        .unwrap();
                    },
                    Some("release") => {
                        let first = self.held.take().unwrap();
                        reply(call, Ok("second".into()));
                        reply(first, Ok("first".into()));
                    },
                    _ => {
                        let id = h.context().plugin.id;
                        h.command(C::ReplyToCall {
                            call,
                            result: Ok(format!("{} from plugin_{id}", msg.name)),
                        })
                        .unwrap();
                    },
                }
            },
            _ => {},
        }
        false
    }
}

/// Binds `Ctrl Alt F11` by default and does nothing else.
pub struct DefaultKey;
impl Plugin for DefaultKey {
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        h.command(C::RegisterDefaultKeybindings(
            r#"keybinds { normal { bind "Ctrl Alt F11" { NoOp; }; }; }"#.into(),
        ))
        .unwrap();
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

/// Guards terminal 0 once a tab holds it, then says so.
pub struct CloseGuard(pub bool);
impl Plugin for CloseGuard {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        h.raw_json(json!({"Subscribe":["PaneUpdate"]})).unwrap();
    }
    fn update(&mut self, event: yinz_plugin_sdk::Event, h: &mut Host<'_>) -> bool {
        let yinz_plugin_sdk::Event::PaneUpdate(manifest) = event else {
            return false;
        };
        let terminal = yinz_plugin_sdk::types::internal_ids::TerminalId::new(0);
        let placed = manifest
            .panes
            .values()
            .flatten()
            .any(|pane| pane.id == yinz_plugin_sdk::types::data::PaneId::Terminal(terminal));
        if self.0 || !placed {
            return false;
        }
        self.0 = true;
        h.command(C::SetPaneCloseGuard {
            pane_id: terminal,
            reason: Some("Still working".into()),
        })
        .unwrap();
        true
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        // The guard was sent to the screen before this frame.
        if self.0 { "GUARD SET" } else { "WAITING" }.into()
    }
}

/// Closes terminal 0 both ways on a key, then says that both calls returned.
pub struct GuardedCloser(pub bool);
impl Plugin for GuardedCloser {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        h.raw_json(json!({"Subscribe":["Key"]})).unwrap();
    }
    fn update(&mut self, event: yinz_plugin_sdk::Event, h: &mut Host<'_>) -> bool {
        if !matches!(event, yinz_plugin_sdk::Event::Key(_)) {
            return false;
        }
        h.raw_json(json!({"CloseTerminalPane":0})).unwrap();
        h.raw_json(json!({"CloseMultiplePanes":[{"Terminal":0}]}))
            .unwrap();
        self.0 = true;
        true
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        if self.0 {
            "CLOSES ANSWERED"
        } else {
            "CLOSER READY"
        }
        .into()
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

pub struct Marker(pub String);
impl Plugin for Marker {
    fn load(&mut self, config: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        if self.0 == "reload" {
            let version = std::env::args().nth(3).unwrap().parse::<usize>().unwrap();
            h.log(&format!("RELOAD_STATE {}",json!({"version":version,"id":h.context().plugin.id,"greeting":config.get("greeting").cloned().unwrap_or_default()})));
            return;
        }
        h.log(&self.0);
        if let Some(error) = self.0.strip_prefix("fail:") {
            if let Some(path) = std::env::args().nth(3) {
                std::fs::write(path, error).unwrap();
            }
            panic!("{error}");
        }
    }
}

#[derive(Default)]
pub struct Ready(bool);
impl Plugin for Ready {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        if let Some(reason) = std::env::args().nth(2) {
            panic!("{reason}");
        }
        h.raw_json(json!({"Subscribe":["ConfigWasWrittenToDisk"]}))
            .unwrap();
    }
    fn update(&mut self, _: yinz_plugin_sdk::Event, _: &mut Host<'_>) -> bool {
        self.0 = true;
        true
    }
    fn render(&mut self, _: usize, _: usize, h: &mut Host<'_>) -> String {
        if self.0 && std::env::args().nth(1).as_deref() == Some("cwd") {
            let bytes = h.fs_read("/host/marker", None, None).unwrap();
            return format!("size {};", String::from_utf8(bytes).unwrap());
        }
        if self.0 {
            "size updated;"
        } else {
            "size ready;"
        }
        .into()
    }
}

pub struct Subscriber(pub String);
impl Plugin for Subscriber {
    fn load(&mut self, config: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        match self.0.as_str() {
            "subscriptions" => {
                for op in ["Subscribe", "Unsubscribe"] {
                    for event in ["PaneUpdate", "TabUpdate"] {
                        h.raw_json(json!({(op):[event]})).unwrap();
                    }
                }
            },
            "both" => {
                h.raw_json(json!({"Subscribe":["PaneUpdate","TabUpdate"]}))
                    .unwrap();
            },
            "startup-keys" => {
                assert_eq!(config["label"], "startup");
                h.raw_json(json!({"Subscribe":["InitialKeybinds"]}))
                    .unwrap();
            },
            event => {
                h.raw_json(json!({"Subscribe":[event]})).unwrap();
            },
        }
    }
}

/// Registers a different set for the second client, and drops the event a message names.
pub struct Registrations;
impl Plugin for Registrations {
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        let events = if h.actor().id == 2 {
            json!(["CustomMessage", "Timer"])
        } else {
            json!(["TabUpdate", "PaneUpdate", "CustomMessage"])
        };
        h.raw_json(json!({"Subscribe":events})).unwrap();
    }
    fn update(&mut self, event: yinz_plugin_sdk::Event, h: &mut Host<'_>) -> bool {
        if let yinz_plugin_sdk::Event::CustomMessage(event, _) = event {
            h.raw_json(json!({"Unsubscribe":[event]})).unwrap();
        }
        false
    }
}

pub struct Placement<const PANE: bool>;
fn signal(h: &mut Host<'_>, name: &str) {
    let label = format!("{} {name}", h.context().plugin.id);
    h.raw_json(json!({"RenameTabWithId":[1,label]})).unwrap();
}
impl<const PANE: bool> Plugin for Placement<PANE> {
    const CAPABILITIES: Capabilities = Recipient::<PANE>::CAPABILITIES;
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        if PANE {
            h.command(C::SetSelectable(false)).unwrap();
        } else {
            h.raw_json(json!({"Subscribe":["CustomMessage"]})).unwrap();
        }
        signal(h, "loaded");
    }
    fn pipe(&mut self, _: PipeMessage, h: &mut Host<'_>) -> bool {
        signal(h, "pipe");
        false
    }
    fn update(&mut self, event: yinz_plugin_sdk::Event, h: &mut Host<'_>) -> bool {
        if let yinz_plugin_sdk::Event::CustomMessage(name, _) = event {
            match name.as_str() {
                "close" => {
                    h.command(C::CloseSelf).unwrap();
                },
                "hide" => {
                    h.command(C::HideSelf).unwrap();
                },
                _ => signal(h, &name),
            }
        }
        true
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        "declared pane".into()
    }
}

#[derive(Default)]
pub struct Storage(String);
impl Plugin for Storage {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        let attr = json!({"name":"text","kind":"Text","indexed":false,"full_text":false,"required":false,"unique":false,"default":null});
        h.raw_json(json!({"DataDefineEntity":{"namespace":null,"allow_destructive":false,"def":{"name":"item","version":1,"attrs":[attr]}}})).unwrap();
        let catalog = h
            .raw_json(json!({"DataCatalog":{"namespace":null}}))
            .unwrap();
        assert_eq!(catalog.as_array().unwrap().len(), 1);
        let result=h.raw_json(json!({"DataFetch":{"request":{"namespace":null,"entity":"item","filter":null,"search":null,"sort":[],"select":["text","rev"],"limit":100,"offset":0,"after_id":null}}})).unwrap();
        let rows = result["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        self.0 = format!("{}!", rows[0][0]["Text"].as_str().unwrap());
        let rev = rows[0][1]["Int"].as_u64().unwrap();
        h.raw_json(json!({"DataApply":{"namespace":null,"mutations":[{"Put":{"entity":"item","uid":"row","expect_rev":rev,"values":[["text",{"Text":self.0}]]}}]}})).unwrap();
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        format!("size {};", self.0)
    }
}

pub struct Scratch<const PANE: bool>;
impl<const PANE: bool> Plugin for Scratch<PANE> {
    const CAPABILITIES: Capabilities = Capabilities {
        render: PANE,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        h.raw_json(json!({"Subscribe":["BeforeClose"]})).unwrap();
    }
    fn update(&mut self, event: yinz_plugin_sdk::Event, h: &mut Host<'_>) -> bool {
        if matches!(event, yinz_plugin_sdk::Event::BeforeClose) {
            if std::env::args().nth(1).as_deref() == Some("blocked-close") {
                h.raw_json(json!({"PaneTabs":{"Close":{"id":1}}})).unwrap();
            }
            for (src, dst) in [
                ("/data/value", "/data/closed"),
                ("/data/closed", "/cache/saved"),
            ] {
                let bytes = h
                    .raw_json(json!({"FsRead":{"path":src,"max_bytes":null,"offset":null}}))
                    .unwrap();
                h.raw_json(json!({"FsWrite":{"path":dst,"contents":bytes,"append":false,"create_dirs":false}})).unwrap();
            }
        }
        false
    }
    fn unload(&mut self, h: &mut Host<'_>) {
        if std::env::args().nth(1).as_deref() == Some("poison") {
            h.raw_json(json!({"FsWrite":{"path":"/cache/unloaded","contents":[1],"append":false,"create_dirs":false}})).unwrap();
        }
    }
}

#[derive(Default)]
pub struct Size(Option<String>);
impl Plugin for Size {
    const CAPABILITIES: Capabilities = Recipient::<true>::CAPABILITIES;
    fn pipe(&mut self, msg: PipeMessage, h: &mut Host<'_>) -> bool {
        if std::env::args().nth(1).as_deref() == Some("ordered")
            && let PipeSource::Cli(pipe) = msg.source
        {
            h.command(C::CliPipeOutput(pipe.clone(), "callback".into()))
                .unwrap();
            self.0 = Some(pipe);
        }
        true
    }
    fn render(&mut self, rows: usize, cols: usize, h: &mut Host<'_>) -> String {
        if let Some(pipe) = self.0.take() {
            h.command(C::CliPipeOutput(pipe, "render".into())).unwrap();
        }
        format!("size {rows}x{cols};")
    }
}

#[derive(Default)]
pub struct Events(String, usize);
impl Plugin for Events {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        if std::env::args().nth(1).as_deref() == Some("mode") {
            h.raw_json(json!({"Subscribe":["ModeUpdate"]})).unwrap();
        } else if std::env::args().nth(1).as_deref() == Some("theme") {
            h.raw_json(json!({"Subscribe":["PluginConfigurationChanged"]}))
                .unwrap();
        } else if std::env::args().nth(1).as_deref() == Some("bindings") {
            h.raw_json(json!({"Subscribe":["InitialKeybinds","CustomMessage","ModeUpdate"]}))
                .unwrap();
        }
    }
    fn update(&mut self, event: yinz_plugin_sdk::Event, h: &mut Host<'_>) -> bool {
        let data = json!(event);
        if std::env::args().nth(1).as_deref() == Some("mode") {
            let mode = &data["ModeUpdate"];
            assert_eq!(mode["base_mode"], "Tab");
            assert!(!mode["keybinds"].as_array().unwrap().is_empty());
            self.0 = "peer-mode".into();
            h.raw_json(
                json!({"RunAction":[{"SwitchModeForAllClients":{"input_mode":"Normal"}},{}]}),
            )
            .unwrap();
        } else if let Some(change) = data.get("PluginConfigurationChanged") {
            self.1 += 1;
            self.0 = format!("{}/{}", change["theme"].as_str().unwrap(), self.1);
        } else if let Some(change) = data.get("CellPixelSizeChanged") {
            self.0 = format!("{}:{}", h.actor().id, change["width"]);
        } else if let Some(change) = data.get("ClientTimezoneChanged") {
            self.0 = format!(
                "{}:{}:{}",
                h.actor().id,
                change["client_id"],
                change["timezone"]
            );
        } else {
            let pos = if data.get("CustomMessage").is_some() {
                h.raw_json(json!({"Unsubscribe":["InitialKeybinds"]}))
                    .unwrap();
                2
            } else if let Some(mode) = data.get("ModeUpdate") {
                let maps = &mode["keybinds"];
                assert_eq!(maps[0][0], "Normal");
                assert_eq!(maps[0][1][0][0]["bare_key"]["Char"], "r");
                3
            } else {
                match data["InitialKeybinds"][0][1][0][0]["bare_key"]["Char"].as_str() {
                    Some("a") => 1,
                    Some("r") => 4,
                    Some("s") => 5,
                    _ => panic!("{data}"),
                }
            };
            h.raw_json(json!({"ShowCursor":[pos,pos]})).unwrap();
            return false;
        }
        true
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        if std::env::args().nth(1).as_deref() == Some("mode") {
            self.0.clone()
        } else {
            format!("size {};", self.0)
        }
    }
}

pub struct BridgeProbe(pub String);
impl Plugin for BridgeProbe {
    const CAPABILITIES: Capabilities = Capabilities {
        pipe: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        match self.0.as_str() {
            "peer-failure" => assert_ne!(
                h.raw_json(json!("GetPluginIds")).unwrap()["client_id"],
                2,
                "peer two failed"
            ),
            "crash" => assert!(
                !std::env::current_exe()
                    .unwrap()
                    .with_file_name("fail")
                    .exists(),
                "attachment failed"
            ),
            "hold" => {
                h.raw_json(json!({"Subscribe":["CustomMessage"]})).unwrap();
            },
            "layout-import" | "claims" => {
                h.raw_json(json!({"Subscribe":["CustomMessage","InputReceived"]}))
                    .unwrap();
            },
            _ => {},
        }
    }
    fn pipe(&mut self, msg: PipeMessage, h: &mut Host<'_>) -> bool {
        let PipeSource::Cli(id) = msg.source else {
            panic!("expected CLI pipe")
        };
        match self.0.as_str() {
            "crash" => panic!("failed pipe"),
            "hold" => {
                h.command(C::BlockCliPipeInput(id.clone())).unwrap();
                h.command(C::CliPipeOutput(id, "reply before retirement".into()))
                    .unwrap();
            },
            "owned" => {
                let ids = h.raw_json(json!("GetPluginIds")).unwrap();
                assert_eq!(ids["plugin_id"], 41);
                assert_eq!(ids["client_id"], 2);
                output(h, id, msg.payload.unwrap());
            },
            _ => panic!("unexpected pipe"),
        }
        false
    }
    fn update(&mut self, event: yinz_plugin_sdk::Event, h: &mut Host<'_>) -> bool {
        use yinz_plugin_sdk::Event;
        match (self.0.as_str(),event){
            ("hold",Event::CustomMessage(..))=>panic!("retire this runtime"),
            ("claims",Event::CustomMessage(..))|("layout-import",Event::InputReceived)=>{h.raw_json(json!("GetPluginIds")).unwrap();}
            ("layout-import",Event::CustomMessage(..))=>assert_eq!(h.raw_json(json!({"NewTabsWithLayout":r#"layout { tab name="first" { pane; }; tab name="second" { pane; }; }"#})).unwrap(),json!([27,12])),
            _=>panic!("filtered event reached guest"),
        }
        false
    }
}

pub struct TabReporter<const PANE: bool>(pub String);
impl<const PANE: bool> Plugin for TabReporter<PANE> {
    const CAPABILITIES: Capabilities = Capabilities {
        render: PANE,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        let events = if PANE && self.0 != "hook" {
            json!(["PaneRenderReport", "CustomMessage"])
        } else {
            json!(["Hook"])
        };
        h.raw_json(json!({"Subscribe":events})).unwrap();
    }
    fn update(&mut self, event: yinz_plugin_sdk::Event, h: &mut Host<'_>) -> bool {
        use yinz_plugin_sdk::{
            types::{
                data::{HookPayload, PaneId},
                internal_ids::TerminalId,
            },
            Event,
        };
        let name = match event {
            Event::Hook {
                point,
                payload: HookPayload::PaneExit { pane_id, cwd, .. },
            } => {
                let cwd = cwd.map(|cwd| format!(" in {}", cwd.display()));
                format!("{point}:{}{}", pane_id.get(), cwd.unwrap_or_default())
            },
            Event::Hook {
                point,
                payload: HookPayload::SessionStart { session_name, .. },
            } => format!(
                "{point}:{session_name}@{}",
                h.context().server.session.as_deref().unwrap()
            ),
            Event::PaneRenderReport(panes) => {
                let line = |id| {
                    panes
                        .get(&PaneId::Terminal(TerminalId::new(id)))
                        .map_or("-", |p| p.viewport[0].as_str())
                };
                format!("{} t1={} t2={}", self.0, line(1), line(2))
            },
            Event::CustomMessage(..) => {
                h.raw_json(json!({"Unsubscribe":["PaneRenderReport"]}))
                    .unwrap();
                format!("{} unsubscribed", self.0)
            },
            _ => return false,
        };
        h.raw_json(json!({"RenameTabWithId":[1,name]})).unwrap();
        false
    }
}

#[derive(Default)]
pub struct ActorProbe(Vec<String>);
impl Plugin for ActorProbe {
    const CAPABILITIES: Capabilities = Recipient::<true>::CAPABILITIES;
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        if std::env::args().nth(1).as_deref() == Some("actor-batch") {
            h.raw_json(json!({"Subscribe":["RunCommandOutput"]}))
                .unwrap();
        }
    }
    fn update(&mut self, event: yinz_plugin_sdk::Event, h: &mut Host<'_>) -> bool {
        if let yinz_plugin_sdk::Event::RunCommandOutput { data, .. } = event {
            self.0.push(format!("{}:{}", h.actor().id, data[0]));
            return true;
        }
        false
    }
    fn pipe(&mut self, msg: PipeMessage, h: &mut Host<'_>) -> bool {
        assert_eq!(h.actor().id, 3);
        assert_eq!(h.raw_json(json!("GetPluginIds")).unwrap()["client_id"], 3);
        assert_ne!(msg.name, "error", "pipe callback failed");
        msg.name == "render"
    }
    fn render(&mut self, _: usize, _: usize, h: &mut Host<'_>) -> String {
        if self.0.is_empty() {
            format!("rendered for {}", h.actor().id)
        } else {
            self.0.join(",")
        }
    }
}

pub struct WebRestart;
impl Plugin for WebRestart {
    const CAPABILITIES: Capabilities = Capabilities {
        web: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        let ids = h.raw_json(json!("GetPluginIds")).unwrap();
        if ids["client_id"] == 1 {
            h.post_plugin("restart", &ids["plugin_id"].to_string())
                .unwrap();
        }
    }
}

/// Saves through its worker when it closes, and gives the worker an endless job before it ends.
#[derive(Default)]
pub struct Saver {
    unloading: bool,
    answer: Option<yinz_plugin_sdk::TaskId>,
}

fn save(line: &str) {
    use std::io::Write;
    let path = std::env::current_exe().unwrap().with_file_name("saved");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(file, "{line}").unwrap();
}

impl Plugin for Saver {
    fn register_workers(
        workers: &mut yinz_plugin_sdk::Workers,
    ) -> Result<(), yinz_plugin_sdk::Error> {
        workers.register("disk", || Disk)
    }
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        h.raw_json(json!({"Subscribe": ["BeforeClose"]})).unwrap();
    }
    fn update(&mut self, event: yinz_plugin_sdk::Event, h: &mut Host<'_>) -> bool {
        match event {
            yinz_plugin_sdk::Event::BeforeClose => h.post_worker("disk", "save", "").unwrap(),
            yinz_plugin_sdk::Event::CustomMessage(name, _) if name == "saved" => {
                assert!(self.unloading);
                save("parent hears it while unloading");
                h.post_worker("disk", "loop", "").unwrap();
            },
            yinz_plugin_sdk::Event::CustomMessage(name, _) if name == "looping" => {
                h.cancel(self.answer.take().unwrap()).unwrap();
            },
            _ => {},
        }
        false
    }
    fn unload(&mut self, h: &mut Host<'_>) {
        self.unloading = true;
        let wait = std::time::Duration::from_secs(60);
        let id = h.sleep(wait, |_| Ok(())).unwrap();
        h.await_unload(id).unwrap();
        self.answer = Some(id);
    }
}

struct Disk;
impl yinz_plugin_sdk::Worker for Disk {
    fn message(
        &mut self,
        name: &str,
        _: &str,
        h: &mut Host<'_>,
    ) -> Result<yinz_plugin_sdk::Job, yinz_plugin_sdk::Error> {
        if name == "save" {
            save("worker saves");
            h.post_plugin("saved", "")?;
            return Ok(yinz_plugin_sdk::Job::Complete);
        }
        save("worker loops");
        h.post_plugin("looping", "")?;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}
