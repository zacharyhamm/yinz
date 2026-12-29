use std::{cell::RefCell, collections::BTreeMap, rc::Rc};
use yinz_plugin_sdk::{
    json,
    palette::{self, Choice, Outcome, Page, Root, Source},
    types::data::EventType,
    Capabilities, Event, Host, Json, Plugin, PluginCommand as C,
};

#[cfg(feature = "ui")]
#[derive(Default)]
pub struct Image<const ONCE: bool> {
    supported: bool,
    sent: std::collections::BTreeSet<u32>,
}
#[cfg(feature = "ui")]
impl<const ONCE: bool> Plugin for Image<ONCE> {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        if !ONCE {
            h.command(C::Subscribe([EventType::ModeUpdate].into()))
                .unwrap();
        }
    }
    fn update(&mut self, event: Event, _: &mut Host<'_>) -> bool {
        if let Event::ModeUpdate(info) = event {
            self.supported = info.capabilities.kitty_graphics;
        }
        true
    }
    fn render(&mut self, _: usize, _: usize, h: &mut Host<'_>) -> String {
        use yinz_plugin_sdk::ui::{image_row, place_image_sequence, png_transmit_sequence};
        if !ONCE && !self.supported {
            return "waiting for graphics".into();
        }
        let id = if ONCE { 42 } else { 45056 };
        let mut frame = String::new();
        if self.sent.insert(if ONCE { 0 } else { h.actor().id }) {
            frame.push_str(&png_transmit_sequence(
                id,
                include_bytes!("../../../yinz-test-support/assets/graphics.png"),
            ));
            frame.push_str(&place_image_sequence(id, 10, 6));
        }
        for row in 0..6 {
            frame.push_str(&format!("\x1b[{};1H{}", row + 1, image_row(id, row, 10)));
        }
        frame
    }
}

#[derive(Default)]
pub struct Zone<const PANE: bool> {
    zones: Rc<RefCell<BTreeMap<String, Json>>>,
    listing: String,
    state: String,
}
fn timezone(h: &mut Host<'_>) -> Json {
    h.raw_json(json!({"GetClientTimezone":{}})).unwrap()
}
impl<const PANE: bool> Zone<PANE> {
    fn query(&mut self, h: &mut Host<'_>) {
        let mut fields = vec![timezone(h)];
        for epoch in [1767225600000_i64, 1782864000000] {
            fields.push(
                h.raw_json(
                    json!({"GetLocalUtcOffset":{"epoch_ms":epoch,"client_id":h.actor().id}}),
                )
                .unwrap(),
            );
        }
        self.state = format!("TZ actor {} {} {}", fields[0], fields[1], fields[2]);
        h.command(C::ListClients).unwrap();
    }
}
impl<const PANE: bool> Plugin for Zone<PANE> {
    const CAPABILITIES: Capabilities = Capabilities {
        render: PANE,
        palette: !PANE,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        let mut events = vec![EventType::ClientTimezoneChanged];
        if PANE {
            events.extend([EventType::ListClients, EventType::Key]);
        }
        h.command(C::Subscribe(events.into_iter().collect()))
            .unwrap();
        if PANE {
            self.query(h);
            return;
        }
        let zones = self.zones.clone();
        let root = Root::Dynamic(Source::new(move |h, request| {
            let label = format!(
                "tzprovider {} {} {}",
                request.context.timezone.as_deref().unwrap_or_default(),
                timezone(h).as_str().unwrap_or_default(),
                zones.borrow().len()
            );
            Ok(Outcome::Actions(vec![Choice::new(
                "tz",
                &label,
                |_, execution| {
                    Ok(Outcome::View(Page::Text {
                        title: "TZ execution".into(),
                        text: execution.context.timezone.clone().unwrap_or_default(),
                    }))
                },
            )]))
        }));
        palette::register(h, "timezone", "Timezone", root).unwrap();
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        match event {
            Event::Key(_) => self.query(h),
            Event::ListClients(clients) => {
                self.listing = clients
                    .iter()
                    .map(|c| json!(c.timezone).to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            },
            Event::ClientTimezoneChanged {
                client_id,
                timezone,
            } => {
                self.zones
                    .borrow_mut()
                    .insert(client_id.to_string(), json!(timezone));
            },
            _ => {},
        }
        PANE
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        let summary = self
            .zones
            .borrow()
            .values()
            .map(Json::to_string)
            .collect::<Vec<_>>()
            .join(",");
        format!("{}\nlisted {}\nzones {summary}", self.state, self.listing)
    }
}

#[derive(Default)]
pub struct Rerun {
    pub host: String,
    pub pane: Json,
    pub state: &'static str,
    pub agent: bool,
    pub counted: bool,
    pub cleared: bool,
    pub cwd: bool,
    pub command: bool,
    pub wrote: bool,
}
impl Rerun {
    fn advance(&mut self, h: &mut Host<'_>) -> bool {
        if self.state == "starting" && self.agent && self.counted {
            self.state = "queued replacement";
            h.raw_json(json!({"RunCommandInPane":{"pane_id":self.pane,"command":{"path":"sh","cwd":"/same","remote_host":self.host},"keep_scrollback":true,"context":{"step":"replace"}}})).unwrap();
        } else if self.state == "queued replacement" && self.cwd && self.command && self.cleared {
            self.state = "fresh checkout";
        }
        true
    }
}
impl Plugin for Rerun {
    const CAPABILITIES: Capabilities = Capabilities {
        pipe: true,
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        self.state = "starting";
        h.raw_json(json!({"Subscribe":["CwdChanged","CommandPaneOpened","CommandPaneReRun"]}))
            .unwrap();
        for name in ["agent_counts_subscribe", "agent_subscribe"] {
            if name == "agent_subscribe" {
                self.pane=h.raw_json(json!({"OpenCommandPane":[{"path":"sh","cwd":"/same","remote_host":"alpha"},{}]})).unwrap();
            }
            h.raw_json(json!({"MessageToPlugin":{"message_name":name,"message_args":{},"plugin_config":{}}})).unwrap();
        }
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        let event = json!(event);
        let change = &event["CwdChanged"];
        if self.state == "queued replacement" && change[0] == self.pane && change[1] == "/same" {
            self.cwd = true;
        }
        for key in ["CommandPaneOpened", "CommandPaneReRun"] {
            if !self.wrote
                && event[key][0] == self.pane["Terminal"]
                && event[key][1]["step"] == "replace"
            {
                self.wrote = true;
                h.raw_json(json!({"WriteCharsToPaneId":["replaced",self.pane]}))
                    .unwrap();
            }
        }
        self.advance(h)
    }
    fn pipe(&mut self, msg: yinz_plugin_sdk::PipeMessage, h: &mut Host<'_>) -> bool {
        if !matches!(msg.name.as_str(), "agent_counts" | "agent_snapshot") {
            return false;
        }
        let data: Json = msg.payload.unwrap().parse().unwrap();
        if msg.name == "agent_counts" {
            match data["total"].as_u64() {
                Some(1) if !self.cleared && !self.command => self.counted = true,
                Some(0) => self.cleared |= self.counted,
                _ => self.state = "unexpected agent count",
            }
        } else {
            let row = &data["panes"][0];
            if row["pane_id"] == self.pane["Terminal"] {
                if self.state == "starting"
                    && row["command"] == "claude"
                    && row["cwd"] == "/same"
                    && row["host"] == "alpha"
                {
                    self.agent = true;
                } else if (self.cleared
                    || self.command
                    || (self.host == "beta" && row["host"] == "beta"))
                    && (row["command"] == "claude" || !row["detected"].is_null())
                {
                    self.state = "stale agent";
                } else if self.state == "queued replacement"
                    && row["command"] == "sh"
                    && row["host"] == self.host
                    && row["detected"].is_null()
                    && row["cwd"] == "/same"
                    && row["status"] == "Running"
                {
                    self.command = h
                        .raw_json(json!({"GetPaneInfo":self.pane}))
                        .unwrap()
                        .get("process_serial")
                        .is_some();
                }
            }
        }
        self.advance(h)
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        self.state.into()
    }
}

pub struct Shared(pub String);
impl Plugin for Shared {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        palette: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        let version = self.0.clone();
        let root = Root::Dynamic(Source::new(move |h, r| {
            assert_eq!(h.actor().id, r.context.client_id);
            if r.query.is_empty() {
                return Ok(Outcome::Actions(vec![]));
            }
            let title = format!("Private {}", r.query);
            let choice = Choice::new("item", &format!("{version}:{}", r.query), move |h, r| {
                assert_eq!(h.actor().id, r.context.client_id);
                Ok(Outcome::View(Page::Text {
                    title: title.clone(),
                    text: format!("client {}", h.actor().id),
                }))
            });
            Ok(Outcome::Actions(vec![choice]))
        }));
        palette::register(h, "shared", "Shared", root).unwrap();
        h.request_render();
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        format!("{} ready", self.0)
    }
}

#[derive(Default)]
pub struct Redraw(bool);
impl Plugin for Redraw {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        h.command(C::Subscribe([EventType::Key].into())).unwrap();
    }
    fn update(&mut self, event: Event, _: &mut Host<'_>) -> bool {
        self.0 |= matches!(event, Event::Key(_));
        self.0
    }
    fn render(&mut self, _: usize, _: usize, h: &mut Host<'_>) -> String {
        if self.0 {
            format!("GRID-R1-C{}!", h.actor().id)
        } else {
            "GRID-READY!".into()
        }
    }
}

#[derive(Default)]
pub struct TabChild {
    keys: usize,
    hidden: bool,
    hides: usize,
    updates: usize,
}
impl Plugin for TabChild {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        h.command(C::Subscribe(
            [EventType::Key, EventType::Visible, EventType::PaneUpdate].into(),
        ))
        .unwrap();
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        match event {
            Event::Key(k) if k.bare_key == yinz_plugin_sdk::types::data::BareKey::Char('c') => {
                h.command(C::CloseSelf).unwrap();
            },
            Event::Key(_) => self.keys += 1,
            Event::Visible(visible) => {
                self.hidden = !visible;
                self.hides += usize::from(self.hidden);
            },
            Event::PaneUpdate(_) if self.hidden => self.updates += 1,
            _ => return false,
        }
        true
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        format!(
            "SDK keys={} hides={} hidden_updates={}",
            self.keys, self.hides, self.updates
        )
    }
}

#[derive(Default)]
pub struct KeyAction {
    action: Option<Json>,
    label: String,
}
impl Plugin for KeyAction {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        let mut args = std::env::args().skip(2);
        self.label = args.next().unwrap();
        self.action = args.next().map(|s| s.parse().unwrap());
        h.command(C::Subscribe([EventType::Key].into())).unwrap();
        if self.label == "open-on-load" {
            let reply = h.raw_json(self.action.take().unwrap()).unwrap();
            self.label = if reply == json!({"Plugin":1}) {
                "opened 1"
            } else {
                "returned"
            }
            .into();
        }
        if self.label == "denied" {
            let error = h.command(C::ListClients).unwrap_err().to_string();
            assert!(error.contains("ReadApplicationState"), "{error}");
            self.label = "OVERLAY DENIED".into();
        }
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        if !matches!(event, Event::Key(_)) {
            return false;
        }
        match self.label.as_str() {
            "symlink version one ready" => {
                h.raw_json(json!({"ReloadPlugin":h.context().plugin.id}))
                    .unwrap();
            },
            "symlink version two ready" => self.label = "stored binding focused replacement".into(),
            "OVERLAY LAUNCHER READY" => {
                h.raw_json(json!({"OpenPluginPaneFloating":{"plugin_url":"content","configuration":{},"floating_pane_coordinates":null,"context":{}}})).unwrap();
            },
            "opener" => {
                if let Some(command) = self.action.take() {
                    let reply = h
                        .raw_json(command)
                        .unwrap_or_else(|err| json!(err.to_string()));
                    h.raw_json(json!({"SetPaneMetadata":[{"Plugin":h.context().plugin.id},"test.launch",reply]})).unwrap();
                }
            },
            _ => return false,
        }
        true
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        self.label.clone()
    }
}

#[derive(Default)]
pub struct ProviderPane(String);
impl Plugin for ProviderPane {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        if std::env::args().nth(1).as_deref() == Some("samplebot") {
            h.raw_json(json!({"RegisterAgentProvider":{"kind":"samplebot","executable":"actual-worker","launch":{"args":["--sample"]}}})).unwrap();
            self.0 = "provider ready".into();
        } else {
            h.command(C::Subscribe(
                [EventType::Key, EventType::AgentProvidersChanged].into(),
            ))
            .unwrap();
            assert!(!has_late_provider(h));
            self.0 = "session ready before optional provider".into();
        }
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        match event {
            Event::Key(key) if key.bare_key == yinz_plugin_sdk::types::data::BareKey::Char('r') => {
                h.raw_json(json!({"RegisterAgentProvider":{"kind":"late-fixture","executable":"late-fixture"}})).unwrap();
                false
            },
            Event::AgentProvidersChanged(providers)
                if providers.iter().any(|p| p.kind == "late-fixture") =>
            {
                assert!(has_late_provider(h));
                self.0 = "late provider available".into();
                true
            },
            _ => false,
        }
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        self.0.clone()
    }
}

fn has_late_provider(h: &mut Host<'_>) -> bool {
    let yinz_plugin_sdk::TypedReply::AgentProviders(providers) =
        h.command(C::GetAgentProviders).unwrap()
    else {
        panic!()
    };
    providers.iter().any(|p| p.kind == "late-fixture")
}

#[derive(Default)]
pub struct MenuPublisher {
    name: String,
    count: usize,
}

impl Plugin for MenuPublisher {
    fn load(&mut self, config: BTreeMap<String, String>, host: &mut Host<'_>) {
        self.name = config["label"].clone();
        host.subscribe_context_menu_activations().unwrap();
        host.put_context_menu_entry(yinz_plugin_sdk::ContextMenuEntry {
            id: "fork_agent".into(),
            label: format!("Choose {}", self.name),
            audience: yinz_plugin_sdk::StatusAudience::Actor,
            priority: config["priority"].parse().unwrap(),
            pane_type: Some(yinz_plugin_sdk::MenuPaneType::Terminal),
            has_selection: Some(false),
        })
        .unwrap();
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        if let Event::ContextMenuEntryActivated(id) = event {
            assert_eq!(id, "fork_agent");
            self.count += 1;
            host.command(C::WriteChars(format!("{}-{}\n", self.name, self.count)))
                .unwrap();
        }
        false
    }
}
