//! Compare SDK plugins with recordings captured from the original Wasm runtimes.
//! Recorded commands run against independent host services, preserving database and filesystem checks.
use super::reference_trace::Trace;
use crate::response::DecodedResponse;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{atomic::AtomicU64, Arc, Mutex},
};
use yinz_terminal::panes::{grid::Grid, terminal_character::TerminalCharacter};
use yinz_types::data::{Event, InputMode, ModeInfo, PipeMessage, PluginCommand};

pub(crate) type Reply = Result<DecodedResponse, String>;
pub(crate) fn json_reply(value: impl serde::Serialize) -> Reply {
    Ok(DecodedResponse::Json(serde_json::to_value(value).unwrap()))
}
pub(crate) type Responder = Arc<dyn Fn(&PluginCommand) -> Option<Reply> + Send + Sync>;
type Commands = Arc<Mutex<Vec<Value>>>;

pub(crate) fn default_reply(command: &PluginCommand) -> Option<Reply> {
    Some(match command {
        PluginCommand::GetProjectProviders => json_reply(serde_json::json!([])),
        PluginCommand::PublishProjectLocations(_) => json_reply(()),
        PluginCommand::GetPluginIds => json_reply(
            serde_json::json!({"plugin_id":1,"client_id":1,"yinz_pid":1234,"initial_cwd":"/work","hostname":"parity-host","host_id":"parity-host-id","max_session_name_bytes":80}),
        ),
        PluginCommand::GetYinzVersion => json_reply("test"),
        PluginCommand::GetLocalTime { epoch_ms } => json_reply(
            chrono::DateTime::from_timestamp_millis(epoch_ms.get())
                .map(|at| at.format("%b %-d, %Y, %-I:%M %p UTC").to_string())
                .unwrap_or_default(),
        ),
        PluginCommand::GetLocalUtcOffset { .. } => json_reply(0),
        PluginCommand::OpenFile(..) => json_reply(()),
        PluginCommand::OpenTerminal(..) => json_reply(()),
        PluginCommand::OpenFileInPlaceOfPlugin(..) => json_reply(()),
        PluginCommand::OpenTerminalInPlaceOfPlugin(..) => json_reply(()),
        PluginCommand::BreakPanesToNewTab(..) => json_reply(()),
        PluginCommand::BreakPanesToTabWithIndex(..) => json_reply(()),
        _ => return None,
    })
}

pub(crate) struct WasmReference {
    commands: Commands,
    responder: Responder,
    trace: Trace,
}
impl WasmReference {
    pub(crate) fn new(
        name: &str,
        configuration: BTreeMap<String, String>,
        filesystem_root: &Path,
        responder: Responder,
    ) -> Self {
        Self::with_clock(name, configuration, filesystem_root, responder, None)
    }
    pub(crate) fn with_clock(
        name: &str,
        configuration: BTreeMap<String, String>,
        filesystem_root: &Path,
        responder: Responder,
        _clock: Option<Arc<AtomicU64>>,
    ) -> Self {
        let mut trace = Trace::new(
            "wasm",
            name,
            serde_json::to_value(configuration).unwrap(),
            filesystem_root,
        );
        let (_, commands) = trace.replay(serde_json::json!(["load"]), |command| responder(command));
        Self {
            commands: Arc::new(Mutex::new(commands)),
            responder,
            trace,
        }
    }
    pub(crate) fn update(&mut self, event: &Event) -> bool {
        self.replay(serde_json::json!(["update", event]))
            .as_bool()
            .unwrap()
    }
    pub(crate) fn pipe(&mut self, message: &PipeMessage) -> Option<bool> {
        serde_json::from_value(self.replay(serde_json::json!(["pipe", message]))).unwrap()
    }
    pub(crate) fn render(&mut self, rows: usize, columns: usize) -> String {
        let result = self.replay(serde_json::json!(["render", rows, columns]));
        if let Some(trap) = result.get("trap") {
            panic!("recorded original runtime render trap: {trap}");
        }
        result.as_str().unwrap().to_owned()
    }
    fn replay(&mut self, input: Value) -> Value {
        let rendering = input[0] == "render";
        let (result, mut commands) = self
            .trace
            .replay(input, |command| (self.responder)(command));
        if rendering {
            // The SDK publishes only the final cursor with the accepted frame.
            let mut cursor = None;
            commands.retain(|command| {
                if command.get("ShowCursor").is_some() {
                    cursor = Some(command.clone());
                    false
                } else {
                    true
                }
            });
            commands.extend(cursor);
        }
        self.commands.lock().unwrap().extend(commands);
        result
    }
    pub(crate) fn take_commands(&self) -> Vec<Value> {
        std::mem::take(&mut *self.commands.lock().unwrap())
    }
}

/// The cells without their button marks, which the recorded frames predate and terminals do not
/// show.
pub(crate) fn without_buttons(
    mut lines: Vec<Vec<TerminalCharacter>>,
) -> Vec<Vec<TerminalCharacter>> {
    for cell in lines.iter_mut().flatten() {
        cell.styles.update(|styles| styles.button = None);
    }
    lines
}

/// The terminal cells, with styles, that a pane of this size shows for a rendered frame.
pub(crate) fn cells(
    frame: &str,
    rows: usize,
    cols: usize,
    mode: &ModeInfo,
) -> Vec<Vec<TerminalCharacter>> {
    let mut grid = Grid::new(
        rows.max(1),
        cols.max(1),
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        mode.style,
        false,
        !mode.capabilities.arrow_fonts,
        true,
        true,
        false,
    );
    vte::Parser::new().advance(
        &mut grid,
        frame.replace("\n\r", "\n").replace('\n', "\n\r").as_bytes(),
    );
    without_buttons(grid.as_character_lines())
}

pub(crate) fn assert_same_cells(
    expected: &[Vec<TerminalCharacter>],
    actual: &[Vec<TerminalCharacter>],
    what: &str,
) {
    let first = expected
        .iter()
        .zip(actual)
        .enumerate()
        .find_map(|(row, (a, b))| {
            a.iter()
                .zip(b)
                .enumerate()
                .find(|(_, (a, b))| a != b)
                .map(|(col, (a, b))| {
                    (
                        row,
                        col,
                        a.character,
                        a.styles.clone(),
                        b.character,
                        b.styles.clone(),
                    )
                })
        });
    let plain = |lines: &[Vec<TerminalCharacter>]| {
        lines
            .iter()
            .map(|row| row.iter().map(|cell| cell.character).collect::<String>())
            .collect::<Vec<_>>()
    };
    assert!(
        expected == actual,
        "{what} first difference {first:?}\nexpected: {:?}\nactual: {:?}",
        plain(expected),
        plain(actual)
    );
}

pub(crate) fn recorded_mode(locked: bool) -> ModeInfo {
    let mut mode = ModeInfo {
        base_mode: Some(if locked {
            InputMode::Locked
        } else {
            InputMode::Normal
        }),
        ..Default::default()
    };
    mode.keybinds = super::reference_trace::legacy_keybinds();
    // The source is a map. Fix its iteration order before either guest sees
    // the event so captures replay the identical input in another process.
    mode.keybinds
        .sort_by_key(|(mode, _)| serde_json::to_string(mode).unwrap());
    for (_, bindings) in &mut mode.keybinds {
        // Replay the defaults captured before the latest-notification shortcut existed.
        bindings.retain(|(_, actions)| {
            !actions.contains(&yinz_types::input::actions::Action::ActivateLastNotification)
        });
        bindings.sort_by_key(|(key, _)| serde_json::to_string(key).unwrap());
    }
    mode
}

// Compare the original ordered mutations while checking the new revision contract separately.
pub(super) fn normalize_run_persistence(commands: Vec<Value>, current: bool) -> Vec<Value> {
    let mut normalized = Vec::new();
    let mut hydrating: Option<Value> = None;
    for mut command in commands {
        let entity = command.pointer("/DataFetch/request/entity").cloned();
        // Hydration revalidates its runs' revs in one read after their paginated entries;
        // the legacy runtime had no such read.
        if current
            && entity == Some(serde_json::json!("agent_run"))
            && hydrating.is_some()
            && command.pointer("/DataFetch/request/filter/In")
                == Some(&serde_json::json!(["uid", hydrating.take()]))
        {
            assert_eq!(
                command["DataFetch"]["request"]["select"],
                serde_json::json!(["uid", "rev"])
            );
            continue;
        }
        hydrating = command
            .pointer("/DataFetch/request/filter/In/1")
            .filter(|_| entity == Some(serde_json::json!("agent_run_entry")))
            .cloned();
        if current && entity == Some(serde_json::json!("agent_run")) {
            assert_eq!(
                command["DataFetch"]["request"]["select"],
                serde_json::json!(["uid", "rev", "payload", "host_id", "yinz_session_name"])
            );
            command["DataFetch"]["request"]["select"] = serde_json::json!(["payload"]);
        }
        let Some(mutations) = command
            .pointer_mut("/DataApply/mutations")
            .and_then(Value::as_array_mut)
        else {
            normalized.push(command);
            continue;
        };
        let run_batch = mutations.iter().any(|mutation| {
            mutation
                .pointer("/Put/entity")
                .or_else(|| mutation.pointer("/Update/entity"))
                == Some(&serde_json::json!("agent_run"))
        });
        if !run_batch {
            normalized.push(command);
            continue;
        }
        for mutation in mutations.iter_mut() {
            let entity = mutation
                .pointer("/Put/entity")
                .or_else(|| mutation.pointer("/Update/entity"))
                .cloned();
            assert!(
                entity == Some(serde_json::json!("agent_run"))
                    || entity == Some(serde_json::json!("agent_run_entry")),
                "run batches contain only metadata and timeline writes"
            );
            if entity == Some(serde_json::json!("agent_run_entry")) {
                let body = mutation.get_mut("Put").unwrap();
                let values = body["values"].as_array_mut().unwrap();
                let worker = values
                    .iter()
                    .find(|pair| pair[0] == "worker_id")
                    .and_then(|pair| pair[1]["Text"].as_str())
                    .map(str::to_owned);
                if let Some(worker) = worker
                    && values.iter().any(|pair| {
                        pair[0] == "event_id"
                            && pair[1]["Text"]
                                .as_str()
                                .is_some_and(|id| id.starts_with("subagent:"))
                    })
                    && let Some(text) = values.iter_mut().find(|pair| pair[0] == "text")
                {
                    text[1]["Text"] = serde_json::json!(format!(
                        "Subagent {worker}:\n{}",
                        text[1]["Text"].as_str().unwrap()
                    ));
                }
                values.retain(|pair| {
                    !matches!(
                        pair[0].as_str(),
                        Some("worker_id" | "conversation_turn_id" | "attribution_resolved")
                    )
                });
            }
            if entity == Some(serde_json::json!("agent_run")) {
                let operation = if mutation.get("Put").is_some() {
                    "Put"
                } else {
                    "Update"
                };
                let body = &mut mutation[operation];
                if current {
                    assert!(
                        body["expect_rev"].as_u64().is_some(),
                        "every service run write carries its author's revision"
                    );
                }
                body["expect_rev"] = Value::Null;
            }
        }
        let writes = std::mem::take(mutations);
        for mutation in writes {
            let mut single = command.clone();
            single["DataApply"]["mutations"] = serde_json::json!([mutation]);
            normalized.push(single);
        }
    }
    normalized
}

#[test]
fn recorded_timeline_keeps_the_subagent_identity_and_the_original_message() {
    use serde_json::json;
    let batch = |entry: Value| {
        json!({"DataApply":{"namespace":"shared:yinz","mutations":[
            {"Put":{"entity":"agent_run","uid":"one","values":[],"expect_rev":3}},
            {"Put":{"entity":"agent_run_entry","uid":"one#1","values":entry}}
        ]}})
    };
    for (event, legacy_text) in [
        ("subagent:started", "Subagent worker-2:\nready"),
        ("prompt", "ready"),
    ] {
        let legacy = batch(json!([
            ["event_id", {"Text":event}], ["text", {"Text":legacy_text}]
        ]));
        let current = batch(json!([
            ["event_id", {"Text":event}], ["text", {"Text":"ready"}],
            ["worker_id", {"Text":"worker-2"}], ["conversation_turn_id", {"Text":"turn-4"}],
            ["attribution_resolved", {"Integer":1}]
        ]));
        assert_eq!(
            normalize_run_persistence(vec![current], true),
            normalize_run_persistence(vec![legacy], false)
        );
    }
}

#[test]
fn run_persistence_comparison_preserves_writes_and_requires_current_guards() {
    use serde_json::json;
    let first = json!({"Put":{"entity":"agent_run","uid":"one","values":[["payload",{"Text":"first"}]],"expect_rev":null}});
    let entry = json!({"Put":{"entity":"agent_run_entry","uid":"one#1","values":[["text",{"Text":"entry"}]],"expect_rev":null}});
    let second = json!({"Put":{"entity":"agent_run","uid":"two","values":[["payload",{"Text":"second"}]],"expect_rev":null}});
    let batch = |mutations: Vec<Value>| json!({"DataApply":{"namespace":"shared:yinz","mutations":mutations}});
    let legacy = vec![
        batch(vec![first.clone(), entry.clone(), second.clone()]),
        json!("GetPluginIds"),
    ];
    let mut guarded_first = first.clone();
    guarded_first["Put"]["expect_rev"] = json!(0);
    let mut guarded_second = second.clone();
    guarded_second["Put"]["expect_rev"] = json!(4);
    let current = vec![
        batch(vec![guarded_first, entry]),
        batch(vec![guarded_second]),
        json!("GetPluginIds"),
    ];
    assert_eq!(
        normalize_run_persistence(current, true),
        normalize_run_persistence(legacy, false)
    );
    assert!(
        std::panic::catch_unwind(|| normalize_run_persistence(vec![batch(vec![first])], true))
            .is_err()
    );

    let fetch = |entity: &str, filter: Value, select: Value| json!({"DataFetch":{"request":{"entity":entity,"filter":filter,"select":select}}});
    let run =
        |uid: &str, select: Value| fetch("agent_run", json!({"Eq":["uid",{"Text":uid}]}), select);
    let columns = json!(["uid", "rev", "payload", "host_id", "yinz_session_name"]);
    let entries = fetch(
        "agent_run_entry",
        json!({"In":["run_id",[{"Text":"one"},{"Text":"two"}]]}),
        json!([]),
    );
    let legacy = vec![run("one", json!(["payload"])), entries.clone()];
    let current = vec![
        run("one", columns),
        entries,
        fetch(
            "agent_run",
            json!({"In":["uid",[{"Text":"one"},{"Text":"two"}]]}),
            json!(["uid", "rev"]),
        ),
    ];
    assert_eq!(
        normalize_run_persistence(current, true),
        normalize_run_persistence(legacy, false)
    );
}

// Native and Wasm builds use different serde_json object-map features. Claude
// interprets --settings as JSON, so object key order is not an argv difference.
// Every other argument remains byte-for-byte comparable.
pub(crate) fn normalize_command_settings(value: &mut Value, current: bool) {
    match value {
        Value::Object(object) => {
            if object.contains_key("path")
                && object.contains_key("args")
                && object.contains_key("target")
                && serde_json::from_value::<yinz_types::command::CommandToRun>(Value::Object(
                    object.clone(),
                ))
                .is_ok()
                && let Some(Value::Array(args)) = object.get_mut("args")
            {
                for index in 1..args.len() {
                    if args[index - 1].as_str() == Some("--settings")
                        && let Some(raw) = args[index].as_str()
                        && let Ok(mut settings) = serde_json::from_str::<Value>(raw)
                    {
                        // The Wasm recordings predate the inline Claude question responder.
                        if current
                            && let Some(groups) = settings
                                .pointer_mut("/hooks/PermissionRequest")
                                .and_then(Value::as_array_mut)
                        {
                            use yinz_types::agent::{claude_prompt_hook, CLAUDE_QUESTION_COMMAND};
                            let responder = claude_prompt_hook(CLAUDE_QUESTION_COMMAND);
                            if groups.last() == Some(&responder) {
                                groups.pop();
                            }
                        }
                        settings.sort_all_objects();
                        args[index] = Value::String(settings.to_string());
                    }
                }
            }
            for child in object.values_mut() {
                normalize_command_settings(child, current);
            }
        },
        Value::Array(values) => {
            for child in values {
                normalize_command_settings(child, current);
            }
        },
        _ => {},
    }
}

#[test]
fn settings_normalization_only_changes_valid_settings_json_in_commands() {
    let mut command = serde_json::to_value(yinz_types::command::CommandToRun {
        path: "claude".into(),
        args: vec![
            "--settings".into(),
            r#"{ "z": [{"b":2,"a":1}], "a": true }"#.into(),
            "--prompt".into(),
            r#"{ "z": 2, "a": 1 }"#.into(),
            "--settings".into(),
            "{broken JSON".into(),
            "--settings".into(),
        ],
        ..Default::default()
    })
    .unwrap();
    normalize_command_settings(&mut command, true);
    assert_eq!(command["args"][1], r#"{"a":true,"z":[{"a":1,"b":2}]}"#);
    assert_eq!(command["args"][3], r#"{ "z": 2, "a": 1 }"#);
    assert_eq!(command["args"][5], "{broken JSON");
    assert_eq!(command["args"][6], "--settings");
    let mut unrelated = serde_json::json!({"args":["--settings", "{ \"z\": 2, \"a\": 1 }"]});
    let expected = unrelated.clone();
    normalize_command_settings(&mut unrelated, true);
    assert_eq!(unrelated, expected);
}
#[test]
fn recorded_launch_comparison_removes_only_the_appended_question_hook() {
    use serde_json::json;
    use yinz_types::agent::{claude_prompt_hook, CLAUDE_QUESTION_COMMAND};
    let question = claude_prompt_hook(CLAUDE_QUESTION_COMMAND);
    let custom = claude_prompt_hook("custom");
    let normalized = |groups: Value, current| {
        let settings = json!({"hooks":{"PermissionRequest":groups}});
        let mut command = serde_json::to_value(yinz_types::command::CommandToRun {
            path: "claude".into(),
            args: vec!["--settings".into(), settings.to_string()],
            ..Default::default()
        })
        .unwrap();
        normalize_command_settings(&mut command, current);
        let settings: Value = serde_json::from_str(command["args"][1].as_str().unwrap()).unwrap();
        settings["hooks"]["PermissionRequest"].clone()
    };
    assert_eq!(normalized(json!([custom, question]), true), json!([custom]));
    assert_eq!(
        normalized(json!([question, custom]), true),
        json!([question, custom])
    );
    assert_eq!(normalized(json!([question]), false), json!([question]));
}

#[test]
fn recorded_agent_comparison_keeps_the_displayed_agent_and_checks_for_drift() {
    use serde_json::json;
    let pane = json!({"pane_id":2, "agent":{"kind":"claude"}});
    let mut current = pane.clone();
    current["provider_agent"] = current["agent"].clone();
    let mut reply = json!([current, format!("{current}\n")]);
    legacy_provider_agents(&mut reply);
    assert_eq!(reply[0], pane);
    let encoded = reply[1].as_str().unwrap().strip_suffix('\n').unwrap();
    assert_eq!(serde_json::from_str::<Value>(encoded).unwrap(), pane);
    current["provider_agent"]["kind"] = json!("codex");
    assert!(std::panic::catch_unwind(move || legacy_provider_agents(&mut current)).is_err());
}

// Retained recordings predate OSC display overlays. Their provider and display
// records must still agree; dedicated OSC tests cover their intentional divergence.
pub(crate) fn legacy_provider_agents(value: &mut Value) {
    match value {
        Value::Object(object) => {
            if object.contains_key("pane_id") && object.contains_key("provider_agent") {
                assert_eq!(object.get("provider_agent"), object.get("agent"));
                object.remove("provider_agent");
            }
            for child in object.values_mut() {
                legacy_provider_agents(child);
            }
            object.sort_keys();
        },
        Value::Array(items) => {
            for child in items {
                legacy_provider_agents(child);
            }
        },
        Value::String(text) if text.contains("\"pane_id\"") && text.contains("\"agent\"") => {
            if let Ok(mut payload) = serde_json::from_str::<Value>(text) {
                let newline = text.ends_with('\n');
                legacy_provider_agents(&mut payload);
                *text = payload.to_string();
                if newline {
                    text.push('\n');
                }
            }
        },
        _ => {},
    }
}
