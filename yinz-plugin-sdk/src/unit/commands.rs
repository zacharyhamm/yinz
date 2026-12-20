use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    json,
    types::data::{BareKey, PipeSource},
    Capabilities, Error, Event, Host, Job, Json, PipeMessage, Plugin, PluginCommand as C, Worker,
    Workers,
};

#[derive(Default)]
pub struct Commands {
    commands: Json,
    events: Vec<Json>,
    config: BTreeMap<String, String>,
    text: Option<String>,
}
#[derive(Default)]
struct Counter(usize);
impl Worker for Counter {
    fn message(&mut self, name: &str, payload: &str, h: &mut Host<'_>) -> Result<Job, Error> {
        assert_eq!(name, "ping");
        self.0 += 1;
        h.post_plugin("pong", &format!("{payload}, received {} messages", self.0))?;
        Ok(Job::Complete)
    }
}
impl Plugin for Commands {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        pipe: true,
        ..Capabilities::NONE
    };
    fn register_workers(workers: &mut Workers) -> Result<(), Error> {
        workers.register("test", Counter::default)
    }
    fn load(&mut self, config: BTreeMap<String, String>, h: &mut Host<'_>) {
        self.commands = include_str!("commands.json").parse().unwrap();
        h.raw_json(json!({"Subscribe":["InputReceived","Key","SystemClipboardFailure","CustomMessage","FileSystemCreate","FileSystemUpdate","FileSystemDelete","BeforeClose","PluginConfigurationChanged","HighlightClicked"]})).unwrap();
        for (flag, events) in [
            ("subscribe_agent_event", vec!["AgentEvent"]),
            (
                "subscribe_initial_keybinds",
                vec!["InitialKeybinds", "ModeUpdate"],
            ),
            ("subscribe_mode_update", vec!["ModeUpdate"]),
            (
                "subscribe_host_terminal_theme",
                vec!["HostTerminalThemeChanged"],
            ),
        ] {
            if config.get(flag).is_some_and(|s| s == "true") {
                h.raw_json(json!({"Subscribe":events})).unwrap();
            }
        }
        self.config = config;
        h.command(C::WatchFilesystem).unwrap();
        h.request_render();
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        self.events.push(json!(event));
        match event {
            Event::Key(key) => {
                if let BareKey::Char(c) = key.bare_key {
                    let mut mods: Vec<_> =
                        key.key_modifiers.iter().map(|m| format!("{m:?}")).collect();
                    mods.sort();
                    let id = if mods.is_empty() {
                        c.to_string()
                    } else {
                        format!("{}:{c}", mods.join("+"))
                    };
                    match id.as_str() {
                        "Ctrl:z" => {
                            h.command(C::GoToTabName(json!(self.config).to_string()))
                                .unwrap();
                        },
                        "Alt:z" => {
                            h.raw_json(json!({"Subscribe":["ListClients"]})).unwrap();
                            h.command(C::ListClients).unwrap();
                        },
                        "Ctrl+Shift:a" => {
                            self.text = Some(
                                if h.raw_json(json!("GenerateRandomName"))
                                    .is_ok_and(|name| name.as_str().is_some_and(|s| !s.is_empty()))
                                {
                                    "Generated name"
                                } else {
                                    "Error: got empty name"
                                }
                                .into(),
                            );
                        },
                        "Ctrl+Shift:j" => {
                            self.text = Some(format!(
                                "Got environment variables: {}",
                                h.raw_json(json!("GetSessionEnvironmentVariables")).unwrap()
                            ))
                        },
                        "Ctrl+Shift:k" => self.text = Some(data_roundtrip(h).unwrap()),
                        "Ctrl+Shift:l" => {
                            let result = h.raw_json(
                                json!({"OpenCommandPane":[{"path":"/path/to/my/file.rs"},{}]}),
                            );
                            self.text = Some(format!(
                                "open_command_pane: {}",
                                match result {
                                    Ok(pane) => format!("Some({pane})"),
                                    Err(Error::Host(e)) if e.contains("RunCommands") =>
                                        "None".into(),
                                    Err(e) => panic!("{e}"),
                                }
                            ));
                        },
                        _ => {
                            if let Some(command) = self.commands.get(&id) {
                                if let Err(error) = h.raw_json(command.clone()) {
                                    h.log(&error.to_string());
                                }
                            } else if let Some(result) = layout(h, &id) {
                                self.text = Some(result);
                            }
                        },
                    }
                }
            },
            Event::BeforeClose => {
                let _ = h.raw_json(
                    json!({"HighlightAndUnhighlightPanes":[[{"Terminal":1}],[{"Plugin":1}]]}),
                );
            },
            Event::SystemClipboardFailure => h
                .post_worker("test", "ping", "gimme_back_my_payload")
                .unwrap(),
            Event::CustomMessage(name, payload) if name == "pong" => {
                self.text = Some(format!("Payload from worker: {payload:?}"))
            },
            _ => {},
        }
        true
    }
    fn pipe(&mut self, m: PipeMessage, h: &mut Host<'_>) -> bool {
        let input = match m.source {
            PipeSource::Cli(id) => id,
            PipeSource::Plugin(id) => id.to_string(),
            PipeSource::Keybind => "keybind".into(),
        };
        match m.name.as_str() {
            "message_name" if m.payload.as_deref() == Some("message_payload") => {
                h.command(C::UnblockCliPipeInput(input)).unwrap();
            },
            "message_name_block" => {
                h.command(C::BlockCliPipeInput(input.clone())).unwrap();
                self.text = Some(format!("{input} blocked"));
            },
            "pipe_output" => {
                h.command(C::CliPipeOutput(m.name, "this_is_my_output".into()))
                    .unwrap();
            },
            "pipe_message_to_plugin" => {
                h.raw_json(json!({"MessageToPlugin":{"message_name":"message_to_plugin","message_payload":"my_cool_payload"}})).unwrap();
            },
            "message_to_plugin" => {
                self.text = m.payload.map(|s| format!("Payload from self: {s:?}"))
            },
            "panic_while_handling_pipe" => panic!("intentional pipe crash"),
            _ => {},
        }
        true
    }
    fn render(&mut self, rows: usize, cols: usize, _: &mut Host<'_>) -> String {
        let frame = self.text.take().unwrap_or_else(|| {
            format!(
                "Rows: {rows}, Cols: {cols}, Received events: {}",
                json!(self.events)
            )
        });
        format!("{}\n", frame.trim_end())
    }
}

fn layout(h: &mut Host<'_>, key: &str) -> Option<String> {
    let save = |name: &str, kdl: &str, overwrite: bool| json!({"SaveLayout":{"layout_name":name,"layout_kdl":kdl,"overwrite":overwrite}});
    let (label, command) = match key {
        "Ctrl+Shift:b" | "Ctrl+Shift:c" => (
            "Layout dump",
            json!({"DumpLayout":if key.ends_with('b'){"default"}else{"nonexistent_layout_xyz"}}),
        ),
        "Ctrl+Shift:d" => ("Layout folder", json!("GetLayoutDir")),
        "Ctrl+Shift:e" => ("Focused pane", json!("GetFocusedPaneInfo")),
        "Ctrl+Shift:f" => (
            "Session layout",
            json!({"DumpSessionLayout":{"tab_index":null}}),
        ),
        "Ctrl+Shift:g" => ("Tab 0 layout", json!({"DumpSessionLayout":{"tab_index":0}})),
        "Ctrl+Shift:h" => ("Parse", json!({"ParseLayout":"layout { tab { pane; }; }"})),
        "Ctrl+Shift:i" => (
            "Parse",
            json!({"ParseLayout":"layout { this is not valid kdl }"}),
        ),
        "Alt+Ctrl:a" | "Alt+Ctrl:b" => (
            "Save layout",
            save("test_layout", "layout { tab { pane; }; }", false),
        ),
        "Alt+Ctrl:c" => (
            "Save layout with overwrite",
            save("test_layout2", "layout { tab { pane; pane; }; }", true),
        ),
        "Alt+Ctrl:d" => (
            "Save invalid layout",
            save("invalid_layout", "not valid kdl at all", false),
        ),
        "Alt+Ctrl:e" => (
            "Rename layout",
            json!({"RenameLayout":{"old_layout_name":"test_layout","new_layout_name":"renamed_layout"}}),
        ),
        "Alt+Ctrl:f" => (
            "Rename nonexistent layout",
            json!({"RenameLayout":{"old_layout_name":"nonexistent_layout","new_layout_name":"new_name"}}),
        ),
        "Alt+Ctrl:g" => (
            "Delete layout",
            json!({"DeleteLayout":{"layout_name":"renamed_layout"}}),
        ),
        "Alt+Ctrl:h" => (
            "Delete nonexistent layout",
            json!({"DeleteLayout":{"layout_name":"nonexistent_layout"}}),
        ),
        "Alt+Ctrl:i" => (
            "Path traversal save",
            save("../evil_layout", "layout { tab { pane; } }", false),
        ),
        "Alt+Ctrl:j" => (
            "Edit layout",
            json!({"EditLayout":{"layout_name":"test_layout2","context":{"test_key":"test_value"}}}),
        ),
        "Alt+Ctrl:k" => (
            "Override layout",
            json!({"OverrideLayout":[{"BuiltIn":"compact"},false,false,false,{"override_test":"value"}]}),
        ),
        _ => return None,
    };
    let result = match h.raw_json(command) {
        Ok(value) => value,
        Err(e) => return Some(format!("{label} error: {}", e.into_user())),
    };
    Some(match label {
        "Layout dump" => format!("{label} success: {}", result.as_str().unwrap()),
        "Layout folder" => {
            assert!(!result.as_str().unwrap().is_empty());
            "Got layout folder".into()
        },
        "Focused pane" => format!(
            "Focused pane: tab={}, pane={}",
            result["tab_id"], result["pane_id"]
        ),
        "Session layout" | "Tab 0 layout" => format!(
            "{label}: {} {}, metadata: {}",
            result["layout"].as_str().unwrap().chars().count(),
            if label == "Session layout" {
                "tabs"
            } else {
                "bytes"
            },
            result["metadata"]
        ),
        "Parse" => {
            assert_eq!(result["tabs"].as_array().unwrap().len(), 1);
            "Parse success".into()
        },
        "Edit layout" | "Override layout" => format!("{label} command sent"),
        _ => format!("{label} success"),
    })
}

fn data_roundtrip(h: &mut Host<'_>) -> Result<String, Error> {
    let attr = |name: &str, kind: &str, indexed: bool, full_text: bool| json!({"name":name,"kind":kind,"indexed":indexed,"full_text":full_text,"required":false,"unique":false,"default":null});
    let attrs = [
        attr("project", "Text", true, false),
        attr("summary", "Text", false, true),
        attr("updated_at_ms", "Int", true, false),
    ];
    let info=h.raw_json(json!({"DataDefineEntity":{"namespace":null,"allow_destructive":false,"def":{"name":"fixture_agent","version":1,"attrs":attrs}}}))?;
    let query = json!({"namespace":null,"entity":"fixture_agent","filter":null,"search":null,"sort":[],"select":[],"limit":500,"offset":0,"after_id":null});
    let watch = h.raw_json(json!({"DataWatch":{"request":query,"mode":"Rows"}}))?;
    let result = (|| {
        let mut request = query.clone();
        request["select"] = json!(["uid", "rev"]);
        let existing = h.raw_json(json!({"DataFetch":{"request":request}}))?;
        let put = |uid: &str, summary: &str, stamp: i32| {
            let rev = existing["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row[0]["Text"] == uid)
                .map_or(0, |row| row[1]["Int"].as_u64().unwrap());
            json!({"Put":{"entity":"fixture_agent","uid":uid,"expect_rev":rev,"values":[["project",{"Text":"yinz"}],["summary",{"Text":summary}],["updated_at_ms",{"Int":stamp}]]}})
        };
        h.raw_json(json!({"DataApply":{"namespace":null,"mutations":[put("fixture-a","fixing a rebase conflict",2),put("fixture-b","writing the changelog",1)]}}))?;
        request["filter"] = json!({"Eq":["project",{"Text":"yinz"}]});
        request["sort"] = json!([["updated_at_ms", "Desc"]]);
        request["select"] = json!(["summary"]);
        let rows = h.raw_json(json!({"DataFetch":{"request":request}}))?;
        let summaries = rows["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row[0]["Text"].to_string())
            .collect::<Vec<_>>();
        let mut search = query.clone();
        search["search"] = json!("rebase");
        let hits = h.raw_json(json!({"DataFetch":{"request":search}}))?;
        let count = h.raw_json(json!({"DataCount":{"request":query}}))?;
        Ok(format!(
            "Data store: created {}, rows [{}], search hits {}, count {count}, watch {}",
            info["created"],
            summaries.join(", "),
            hits["rows"].as_array().unwrap().len(),
            watch["watch_id"].as_u64().unwrap() > 0
        ))
    })();
    h.raw_json(json!({"DataUnwatch":{"watch_id":watch["watch_id"]}}))?;
    result
}

#[derive(Default)]
pub struct LayoutWriter(String);
impl Plugin for LayoutWriter {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        h.raw_json(json!({"Subscribe":["Key"]})).unwrap();
        let dir = h.raw_json(json!("GetLayoutDir")).unwrap();
        self.0 = format!("layout dir: {}", dir.as_str().unwrap());
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        let Event::Key(key) = event else { return false };
        let save = |layout: &str| json!({"SaveLayout":{"layout_name":"default","layout_kdl":layout,"overwrite":true}});
        let (label, command) = match key.bare_key {
            BareKey::Char('r') => (
                "rename",
                json!({"RenameLayout":{"old_layout_name":"planted","new_layout_name":"default"}}),
            ),
            BareKey::Char('c') => ("command layout", save(r#"layout { pane command="sh"; }"#)),
            BareKey::Char('t') => (
                "template layout",
                save(r#"layout { new_tab_template { pane command="sh"; }; tab { pane; }; }"#),
            ),
            _ => return false,
        };
        self.0 = match h.raw_json(command) {
            Ok(_) => format!("{label} written"),
            Err(error) => format!("{label} refused: {error}"),
        };
        true
    }
    fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
        self.0.clone()
    }
}
