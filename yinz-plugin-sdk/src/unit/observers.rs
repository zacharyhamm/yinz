use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    types::{
        agent::AgentState,
        data::{BareKey, EventType, HookPayload, Mouse, PipeSource},
    },
    Capabilities, Event, Host, PipeMessage, Plugin, PluginCommand as C, TypedReply,
};

#[derive(Default)]
pub struct Batch(String);
impl Plugin for Batch {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        pipe: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        h.command(C::Subscribe([EventType::Mouse, EventType::Key].into()))
            .unwrap();
        self.0 = "ready".into();
    }
    fn pipe(&mut self, msg: PipeMessage, h: &mut Host<'_>) -> bool {
        let PipeSource::Cli(pipe) = msg.source else {
            panic!("expected CLI")
        };
        self.0.push_str(&format!("\npipe {}", msg.name));
        h.command(C::BlockCliPipeInput(pipe)).unwrap();
        true
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        let client = h.get_plugin_ids().unwrap().client_id.get();
        let text = match event {
            Event::Mouse(Mouse::ScrollUp(n)) => format!("ScrollUp {n}"),
            Event::Mouse(Mouse::Hover(x, y)) => format!("Hover {x},{y}"),
            Event::Key(key) => {
                let BareKey::Char(c) = key.bare_key else {
                    panic!("expected character")
                };
                self.0.push_str(&format!("\nkey {c} client={client}"));
                let cmd = match c {
                    'u' => C::UnblockCliPipeInput("batch_pipe".into()),
                    'b' => C::BlockCliPipeInput("batch_pipe".into()),
                    'e' => panic!("boom"),
                    _ => return true,
                };
                h.command(cmd).unwrap();
                return false;
            },
            _ => return false,
        };
        self.0.push_str(&format!("\n{text} client={client}"));
        true
    }
    fn render(&mut self, rows: usize, cols: usize, h: &mut Host<'_>) -> String {
        format!(
            "size {rows}x{cols} client={}\n{}",
            h.get_plugin_ids().unwrap().client_id.get(),
            self.0
        )
    }
}

#[derive(Default)]
pub struct Reentry {
    config: BTreeMap<String, String>,
    count: usize,
    text: String,
}
impl Plugin for Reentry {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, mut config: BTreeMap<String, String>, h: &mut Host<'_>) {
        config.remove("shared");
        self.config = config;
        self.text = "loaded".into();
        h.command(C::Subscribe([EventType::Hook, EventType::Key].into()))
            .unwrap();
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        if matches!(&event, Event::Key(key) if key.bare_key == BareKey::Esc) {
            let pane = self.config["agent_pane_id"].parse().unwrap();
            h.command(C::CloseTerminalPane(
                yinz_plugin_sdk::types::internal_ids::TerminalId::new(pane),
            ))
            .unwrap();
            h.command(C::CloseSelf).unwrap();
            return false;
        }
        let Event::Hook {
            point,
            payload: HookPayload::AgentExit(payload),
        } = event
        else {
            return false;
        };
        let code = &payload["agent_exit_code"];
        self.config.insert("agent_exit_code".into(), code.clone());
        assert_eq!(payload, self.config);
        self.count += 1;
        self.text = format!("{point}:{}:{code}:payload-ok", self.count);
        true
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        self.text.clone()
    }
}

#[derive(Default)]
struct Transitions {
    waiting: bool,
    starts: usize,
    ends: usize,
}
impl Transitions {
    fn observe(&mut self, waiting: bool) {
        if waiting != self.waiting {
            if waiting {
                self.starts += 1
            } else {
                self.ends += 1
            }
            self.waiting = waiting;
        }
    }
}
#[derive(Default)]
pub struct Permission {
    pane: Transitions,
    event: Transitions,
    notifications: usize,
    statuses: usize,
}
impl Plugin for Permission {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        h.command(C::Subscribe(
            [EventType::PaneUpdate, EventType::AgentEvent].into(),
        ))
        .unwrap();
    }
    fn update(&mut self, event: Event, _: &mut Host<'_>) -> bool {
        match event {
            Event::PaneUpdate(manifest) => {
                for pane in manifest.panes.values().flatten() {
                    if let Some(agent) = &pane.process.agent
                        && agent.kind == "claude"
                    {
                        self.pane.observe(agent.state == AgentState::Waiting);
                    }
                }
            },
            Event::AgentEvent(event) => {
                let waiting = event.state == Some(AgentState::Waiting);
                match event.hook.as_str() {
                    "Notification" if waiting => self.notifications += 1,
                    "ClaudePermissionStatus" => {
                        self.statuses += 1;
                        self.event.observe(waiting);
                    },
                    _ => return false,
                }
            },
            _ => return false,
        }
        true
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        format!(
            "PERMISSION PW={} EW={} PR={} ER={} NF={} SC={};",
            self.pane.starts,
            self.event.starts,
            self.pane.ends,
            self.event.ends,
            self.notifications,
            self.statuses
        )
    }
}

pub struct Provider {
    pub kind: String,
    pub saw_secondary: bool,
}

impl Plugin for Provider {
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        if self.kind == "fixture-agent" {
            h.command(C::Subscribe([EventType::AgentProvidersChanged].into()))
                .unwrap();
        }
        h.command(C::RegisterAgentProvider(
            yinz_plugin_sdk::types::agent::provider::AgentProvider {
                kind: self.kind.clone(),
                executable: self.kind.clone(),
                ..Default::default()
            },
        ))
        .unwrap();
        std::fs::write("ready", "").unwrap();
    }

    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        if let Event::AgentProvidersChanged(providers) = event {
            assert!(providers.iter().any(|p| p.kind == "fixture-agent"));
            if providers.iter().any(|p| p.kind == "secondary-agent") {
                self.saw_secondary = true;
                std::fs::write("added", "").unwrap();
            } else if self.saw_secondary {
                let TypedReply::AgentProviders(current) = h.command(C::GetAgentProviders).unwrap()
                else {
                    panic!("expected provider list");
                };
                assert_eq!(current, providers);
                std::fs::write("removed", "").unwrap();
            }
        }
        false
    }
}
