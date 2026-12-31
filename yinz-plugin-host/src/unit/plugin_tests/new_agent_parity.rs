//! Replay the original new-agent recordings against the Rust plugin.
use super::{
    data_parity::DataHost,
    project_store_parity::session_row_defs,
    runtime_parity::{
        assert_same_cells, cells, default_reply, json_reply, normalize_command_settings, Responder,
        WasmReference,
    },
};
use crate::response::DecodedResponse;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use yinz_agent_runtime::launch;
use yinz_builtins::new_agent::NewAgent;
use yinz_plugin_sdk::{
    protocol,
    testing::{parent, Harness},
    v1, Actor, TypedReply,
};
use yinz_types::{
    data::*,
    internal_ids::{PluginId, TabPosition, TerminalId},
};

const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};

const VIEWPORTS: [(usize, usize); 5] = [(30, 120), (30, 100), (20, 60), (12, 34), (6, 20)];

type Calls = Arc<Mutex<Vec<(PluginCommand, Result<Value, String>)>>>;

struct Replay {
    recording: WasmReference,
    /// The recorded commands of the current step, with the test host's replies.
    calls: Calls,
    plugin: Harness<NewAgent>,
    /// The SDK context of every probe so far, by its recorded kind and number.
    probes: BTreeMap<(String, String), BTreeMap<String, String>>,
    /// The probes whose replies the plugin still accepts.
    live: Vec<(String, String)>,
    /// Whether the SDK currently holds its own command result subscription.
    subscribed: bool,
    /// Second replies to a finished probe, which the recording applied again. A host answers
    /// each command once, and the SDK completes each task once.
    repeated: usize,
    _root: tempfile::TempDir,
}

impl Replay {
    fn new(config: BTreeMap<String, String>, responder: Responder) -> Self {
        let root = tempfile::tempdir().unwrap();
        let calls = Calls::default();
        let recorded = calls.clone();
        let record = move |command: &PluginCommand| {
            let reply = responder(command);
            let value = match &reply {
                None => Ok(Value::Null),
                Some(Ok(DecodedResponse::Json(value))) => Ok(value.clone()),
                Some(Ok(DecodedResponse::Bytes(bytes))) => Ok(json!(bytes)),
                Some(Err(error)) => Err(error.clone()),
            };
            recorded.lock().unwrap().push((command.clone(), value));
            reply
        };
        let recording = WasmReference::new(
            "new-agent",
            config.clone(),
            root.path(),
            Arc::new(move |command| {
                let reply = record(command);
                // The plugin also declares the rows of a session, which the recordings predate.
                if matches!(command, PluginCommand::DataDefineEntity { def, .. } if def.name == "agent_assignment")
                {
                    for def in session_row_defs() {
                        record(&PluginCommand::DataDefineEntity {
                            namespace: Some(agent_proto::store::SHARED.into()),
                            def,
                            allow_destructive: false,
                        });
                    }
                }
                reply
            }),
        );
        let plugin = NewAgent::new(launch::plan, launch::command_in_context);
        let mut replay = Self {
            recording,
            calls,
            plugin: Harness::start(plugin, parent()).unwrap(),
            probes: BTreeMap::new(),
            live: vec![],
            subscribed: false,
            repeated: 0,
            _root: root,
        };
        replay.expect_recorded_commands(None);
        replay.plugin.load(CLIENT, config, false).unwrap();
        replay.plugin.verify().unwrap();
        replay
    }

    /// Script the recorded step's commands, in order, as the only ones the plugin may send.
    /// `answered` is the probe this step completes.
    fn expect_recorded_commands(&mut self, answered: Option<(String, String)>) -> Vec<Value> {
        let results = |subscribe: bool| {
            let events = [EventType::RunCommandResult].into();
            if subscribe {
                PluginCommand::Subscribe(events)
            } else {
                PluginCommand::Unsubscribe(events)
            }
        };
        self.live.retain(|probe| Some(probe) != answered.as_ref());
        let calls = std::mem::take(&mut *self.calls.lock().unwrap());
        let mut sent = vec![];
        let mut probing = false;
        for (command, reply) in calls {
            match command {
                // The SDK supplies this plugin's identity at initialization.
                PluginCommand::GetPluginIds => continue,
                // The SDK subscribes to command results while it waits for one.
                PluginCommand::Subscribe(mut events) => {
                    events.remove(&EventType::RunCommandResult);
                    // The recordings predate the redraw on theme changes.
                    if events.contains(&EventType::Key) {
                        assert!(events.insert(EventType::ModeUpdate));
                    }
                    self.plugin
                        .expect(PluginCommand::Subscribe(events), TypedReply::Unit(()))
                        .unwrap();
                    continue;
                },
                // The SDK correlates replies, so the plugin no longer numbers its probes.
                PluginCommand::RunCommand(argv, env, cwd, context, limit, stream) => {
                    if !std::mem::replace(&mut probing, true) {
                        self.live.clear();
                    }
                    if !std::mem::replace(&mut self.subscribed, true) {
                        self.plugin
                            .expect(results(true), TypedReply::Unit(()))
                            .unwrap();
                    }
                    let command =
                        PluginCommand::RunCommand(argv, env, cwd, BTreeMap::new(), limit, stream);
                    let probe = (
                        context["git_probe"].clone(),
                        context["git_probe_id"].clone(),
                    );
                    let serial = self.probes.len() as u64 + 1;
                    self.plugin.expect_run_command(command, serial).unwrap();
                    let token = format!("yinz.sdk:{}:{serial}", parent().plugin.generation);
                    let context = BTreeMap::from([("yinz.sdk.request".to_owned(), token)]);
                    self.probes.insert(probe.clone(), context);
                    self.live.push(probe);
                    continue;
                },
                _ => {},
            }
            if command == PluginCommand::CloseSelf {
                self.live.clear();
            }
            let command = with_current_settings(protocol::encode_command(command).unwrap());
            self.plugin.expect_raw(command.clone(), reply);
            sent.push(command);
        }
        if self.live.is_empty() && std::mem::take(&mut self.subscribed) {
            self.plugin
                .expect(results(false), TypedReply::Unit(()))
                .unwrap();
        }
        sent
    }

    fn event(&mut self, event: Event) -> Vec<Value> {
        self.event_as(&event, event.clone())
    }

    /// Deliver `current` where the recording has `recorded`.
    fn event_as(&mut self, recorded: &Event, current: Event) -> Vec<Value> {
        let redraw = self.recording.update(recorded);
        let commands = self.expect_recorded_commands(None);
        let done = self.plugin.update(CLIENT, current).unwrap();
        assert_eq!(
            done.render_requested, redraw,
            "update decision for {recorded:?}"
        );
        self.plugin.verify().unwrap();
        commands
    }

    fn probe(&mut self, kind: &str, id: &str, code: Option<i32>, stdout: &str) {
        let result =
            |context| Event::RunCommandResult(code, stdout.as_bytes().to_vec(), vec![], context);
        let redraw = self.recording.update(&result(BTreeMap::from([
            ("git_probe".into(), kind.into()),
            ("git_probe_id".into(), id.into()),
        ])));
        let probe = (kind.to_owned(), id.to_owned());
        let repeated = redraw && !self.live.contains(&probe);
        self.repeated += usize::from(repeated);
        let context = self.probes[&probe].clone();
        self.expect_recorded_commands(Some(probe));
        let done = self.plugin.update(CLIENT, result(context)).unwrap();
        assert_eq!(
            done.render_requested,
            redraw && !repeated,
            "{kind} reply for probe {id}"
        );
        self.plugin.verify().unwrap();
    }

    fn key(&mut self, key: &str) -> Vec<Value> {
        self.event(Event::Key(key.parse().unwrap()))
    }

    fn tabs(&mut self, count: usize) {
        for _ in 0..count {
            self.key("Tab");
        }
    }

    fn snapshot(&mut self, payload: Value) -> Vec<Value> {
        let message = PipeMessage::new(
            PipeSource::Plugin(PluginId::new(2)),
            "agent_snapshot",
            &Some(payload.to_string()),
            &None,
            false,
        );
        let redraw = self.recording.pipe(&message);
        let commands = self.expect_recorded_commands(None);
        let done = self.plugin.pipe(CLIENT, message).unwrap();
        assert_eq!(Some(done.render_requested), redraw);
        self.plugin.verify().unwrap();
        commands
    }

    fn render(&mut self, rows: usize, cols: usize, removed: bool) {
        let recorded = self.recording.render(rows, cols);
        {
            // The plugin sends only the final cursor with each frame.
            let mut calls = self.calls.lock().unwrap();
            let last = calls.pop();
            calls.clear();
            calls.extend(last);
            assert!(calls
                .iter()
                .all(|(command, _)| matches!(command, PluginCommand::ShowCursor(_))));
        }
        self.expect_recorded_commands(None);
        let done = self.plugin.render(CLIENT, rows, cols).unwrap();
        self.plugin.verify().unwrap();
        let Ok(v1::Value::Frame(frame)) = done.value else {
            panic!("missing frame: {done:?}")
        };
        let cells = |frame: &str| cells(frame, rows, cols, &ModeInfo::default());
        let mut expected = cells(&recorded);
        let actual = cells(&frame);
        if removed {
            // The recording automatically chose Codex. Only the cleared agent row differs.
            for (old, new) in expected.iter_mut().zip(&actual) {
                let [before, after] = [&*old, new]
                    .map(|row| row.iter().map(|cell| cell.character).collect::<String>());
                if before.trim() == "Agent: Codex ▾" {
                    assert_eq!(after, before.replace("Codex ▾", " ▾     "));
                    old.clone_from(new);
                }
            }
        }
        assert_same_cells(&expected, &actual, &format!("{rows}x{cols}"));
    }

    fn viewports(&mut self) {
        for (rows, cols) in VIEWPORTS {
            self.render(rows, cols, false);
        }
    }
}

/// Claude's inline hook settings as they are now. The recorded ones must differ only in key
/// order and the question responder added since.
fn with_current_settings(mut command: Value) -> Value {
    let recorded = command.clone();
    let Some(Value::Array(args)) = command.pointer_mut("/OpenCommandPaneNearPlugin/0/args") else {
        return command;
    };
    if let Some(flag) = args.iter().position(|arg| arg == "--settings") {
        args[flag + 1] = launch::claude_hook_settings_argument().into();
    }
    let normalized = |mut command: Value, current| {
        normalize_command_settings(&mut command, current);
        command
    };
    assert_eq!(
        normalized(command.clone(), true),
        normalized(recorded, false)
    );
    command
}

fn replay(config: BTreeMap<String, String>) -> Replay {
    Replay::new(config, responder())
}

fn agent(command: Option<&str>, host: Option<&str>) -> Value {
    json!({"panes":[{"pane_id":7,"title":"agent","command":command,"cwd":"/work/topic","host":host,"status":"Running","tab":[1,"work"]}],"activity":{},"manual_kinds":{}})
}

fn from_pane_7(mode: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (mode.into(), "true".into()),
        ("caller_terminal_pane_id".into(), "7".into()),
        (
            "caller_terminal_pane_ref".into(),
            super::reference_trace::FIXTURE_PANE_REF.into(),
        ),
    ])
}

fn responder() -> Responder {
    configured_responder(false, false)
}
fn configured_responder(projects: bool, fail_open: bool) -> Responder {
    let data = DataHost::new("new-agent-parity");
    let responder = data.responder(Arc::new(move |command| {
        Some(match command {
            PluginCommand::GetAgentProviders => json_reply(serde_json::json!([])),
            PluginCommand::SpawnAgent { .. } => if fail_open {Err("fixture launch failed".into())} else {json_reply(json!({"pane_id":{"Terminal":11},"branch":"topic","cwd":"/work/.worktrees/topic"}))},
            PluginCommand::OpenCommandPaneNearPlugin(..) => {
                json_reply((!fail_open).then_some(PaneId::Terminal(TerminalId::new(12))))
            },
            PluginCommand::GetPaneInfo(..) => {
                json_reply(())
            },
            _ => return default_reply(command),
        })
    }));
    if projects {
        for def in agent_proto::store::shared_defs() {
            responder(&PluginCommand::DataDefineEntity {
                namespace: Some(agent_proto::store::SHARED.into()),
                def,
                allow_destructive: false,
            })
            .unwrap()
            .unwrap();
        }
        data.apply(
            agent_proto::store::SHARED,
            &[
                Mutation::put("project")
                    .set("name", "alpha")
                    .set("root", "/work/alpha")
                    .set("worktree_dir", "../alpha trees")
                    .build(),
                Mutation::put("project")
                    .set("name", "beta")
                    .set("root", "/work/beta")
                    .set("worktree_dir", "/tmp/beta trees")
                    .build(),
            ],
        );
    }
    responder
}

fn tab(rows: usize, cols: usize) -> Event {
    Event::TabUpdate(vec![TabInfo {
        active: true,
        display_area_columns: yinz_types::position::ColumnCount::new(cols),
        viewport_rows: yinz_types::position::RowCount::new(rows),
        ..Default::default()
    }])
}

fn sent<'a>(commands: &'a [Value], name: &str) -> &'a Value {
    commands
        .iter()
        .find_map(|command| command.get(name))
        .unwrap_or_else(|| panic!("no {name} in {commands:?}"))
}

#[test]
fn new_agent_rust_plugin_matches_recorded_navigation_suggestions_and_submit() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "new_agent_actual_runtimes_match_form_navigation_probe_suggestions_and_submit",
    );
    let mut replay = replay(BTreeMap::from([("caller_cwd".into(), "/work".into())]));
    replay.viewports();
    for (rows, cols) in [(30, 120), (14, 80), (60, 240)] {
        replay.event(tab(rows, cols));
    }
    replay.probe("branches", "1", Some(0), "main\ntopic\nother\n");
    replay.probe(
        "worktrees",
        "1",
        Some(0),
        "worktree /work\n\nworktree /work/.worktrees/topic\n\nworktree /outside/other\n",
    );
    for _ in 0..12 {
        replay.key("Tab");
        replay.render(25, 60, false);
    }
    replay.key("Enter");
    replay.viewports();
    // The create button wraps to project; branch is the ninth field.
    replay.tabs(9);
    replay.key("Enter");
    replay.event(Event::PastedText("topic".into()));
    replay.key("Enter");
    replay.tabs(4);
    let commands = replay.key("Enter");
    sent(&commands, "SpawnAgent");
    assert_eq!(replay.repeated, 0);
}

#[test]
fn new_agent_rust_plugin_matches_recorded_prompt_and_missing_source_modes() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "new_agent_actual_runtimes_match_prefilled_prompt_and_missing_source_modes",
    );
    for config in [
        BTreeMap::from([(
            "initial_prompt".into(),
            "Todo #1: multiline\n\nKeep **all** this prompt, including 雪.".into(),
        )]),
        BTreeMap::from([("duplicate_focused".into(), "true".into())]),
        BTreeMap::from([("fork_focused".into(), "true".into())]),
    ] {
        let duplicate = config.contains_key("duplicate_focused");
        let mut replay = replay(config);
        replay.viewports();
        if duplicate {
            // The recording closed again for a key its pane could still receive. A duplicate
            // has no pane now, and has already closed itself.
            assert!(!replay.recording.update(&Event::Key("Esc".parse().unwrap())));
            assert!(replay.calls.lock().unwrap().is_empty());
            continue;
        }
        replay.key("Esc");
    }
}

#[test]
fn new_agent_rust_plugin_matches_recorded_fork_and_duplicate_sources() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "new_agent_actual_runtimes_match_fork_waiting_ready_missing_and_duplicate",
    );
    for (duplicate, command, host) in [
        (false, Some("codex"), None),
        (false, None, None),
        (true, Some("claude"), Some("build-box")),
        (true, None, None),
    ] {
        let mode = if duplicate {
            "duplicate_focused"
        } else {
            "fork_focused"
        };
        let mut replay = replay(from_pane_7(mode));
        replay.viewports();
        if !duplicate {
            replay.key("Tab");
            replay.key("Enter");
            replay.viewports();
        }
        let commands = replay.snapshot(agent(command, host));
        if duplicate && command.is_some() {
            sent(&commands, "OpenCommandPaneNearPlugin");
        }
        replay.viewports();
        if !duplicate {
            let commands = replay.key("Enter");
            if command.is_some() {
                sent(&commands, "OpenCommandPaneNearPlugin");
            }
        }
    }
}

#[test]
fn new_agent_rust_plugin_matches_recorded_provider_refresh_and_launch_errors() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "new_agent_actual_runtimes_match_provider_refresh_and_launch_errors",
    );
    let mut replay = Replay::new(BTreeMap::new(), configured_responder(false, true));
    let descriptor = json!({"kind":"fixture-agent","executable":"fixture-agent","launch":{
        "efforts":{"high":["--high"]},"permissions":{"skip":["--skip"]},
        "permission_descriptions":{"skip":"Fixture skip description"}
    }});
    let providers = || serde_json::from_value(json!([descriptor.clone()])).unwrap();
    replay.event(Event::AgentProvidersChanged(providers()));
    replay.key("Tab");
    replay.key("Enter");
    for _ in 0..6 {
        replay.key("Down");
    }
    replay.key("Enter");
    replay.tabs(2);
    replay.key("Enter");
    replay.key("Down");
    replay.key("Enter");
    replay.key("Tab");
    replay.key("Enter");
    replay.key("Down");
    replay.key("Enter");
    replay.viewports();
    // Disable branch creation, then submit the registered provider's launch.
    replay.tabs(2);
    replay.key("Enter");
    replay.tabs(6);
    let commands = replay.key("Enter");
    let spawn = sent(&commands, "SpawnAgent");
    assert_eq!(spawn["spec"]["kind"], "Fixture-agent");
    assert_eq!(spawn["spec"]["effort"], "high");
    assert_eq!(spawn["spec"]["permission_mode"], "skip");
    replay.viewports();
    replay.event(Event::AgentProvidersChanged(providers()));
    replay.viewports();
    let mut changed = descriptor.clone();
    changed["launch"]["efforts"] = json!({});
    changed["launch"]["permissions"] = json!({});
    changed["launch"]["permission_descriptions"] = json!({});
    replay.event(Event::AgentProvidersChanged(
        serde_json::from_value(json!([changed])).unwrap(),
    ));
    replay.viewports();
    replay.event(Event::AgentProvidersChanged(vec![]));
    for (rows, cols) in VIEWPORTS {
        replay.render(rows, cols, true);
    }
    // The old form submitted the first provider after removal. Require a new choice.
    let enter = Event::Key("Enter".parse().unwrap());
    replay.recording.update(&enter);
    assert!(matches!(
        replay.calls.lock().unwrap().as_slice(),
        [(PluginCommand::SpawnAgent { .. }, _)]
    ));
    replay.plugin.update(CLIENT, enter).unwrap();
    replay.plugin.verify().unwrap();
    for (rows, cols) in VIEWPORTS {
        replay.recording.render(rows, cols);
    }
}

#[test]
fn new_agent_rust_plugin_matches_recorded_project_probes_and_manual_edits() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "new_agent_actual_runtimes_match_project_probe_defaults_stale_replies_and_manual_edits",
    );
    let mut replay = Replay::new(
        BTreeMap::from([("caller_cwd".into(), "/outside/linked".into())]),
        configured_responder(true, false),
    );
    replay.probe(
        "worktrees",
        "1",
        Some(0),
        "worktree /work/alpha\n\nworktree /outside/linked\n\nworktree /work/alpha/.trees/topic\n",
    );
    replay.viewports();
    replay.tabs(10);
    replay.key("Enter");
    replay.key("Ctrl a");
    replay.key("Ctrl k");
    replay.event(Event::PastedText("/manual".into()));
    replay.key("Enter");
    // Repeated: this probe already completed. The recording applied it without an exit code,
    // which the plugin's unit tests cover with a first reply.
    replay.probe(
        "worktrees",
        "1",
        None,
        "worktree /work/alpha\n\nworktree /outside/linked\n",
    );
    replay.viewports();
    replay.tabs(3);
    replay.key("Enter");
    replay.key("Down");
    replay.key("Down");
    replay.key("Enter");
    replay.viewports();
    replay.probe("branches", "1", Some(0), "stale-branch\n");
    replay.probe("branches", "2", Some(1), "failed-branch\n");
    // Repeated: the failure above already completed this probe.
    replay.probe("branches", "2", Some(0), " main\n\n beta-topic \n");
    replay.tabs(8);
    replay.key("Enter");
    replay.event(Event::PastedText("topic".into()));
    replay.key("Enter");
    replay.tabs(4);
    let commands = replay.key("Enter");
    let spawn = sent(&commands, "SpawnAgent");
    assert_eq!(spawn["source_directory"], "/work/beta");
    assert_eq!(spawn["spec"]["worktree_dir"], "/tmp/beta trees");
    assert_eq!(
        replay.repeated, 2,
        "only the two repeated replies may differ from the recording"
    );
}

#[test]
fn new_agent_rust_plugin_matches_recorded_failed_fork_and_duplicate_open() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "new_agent_actual_runtimes_match_failed_fork_and_duplicate_open",
    );
    for mode in ["fork_focused", "duplicate_focused"] {
        let mut replay = Replay::new(from_pane_7(mode), configured_responder(false, true));
        let commands = replay.snapshot(agent(Some("codex"), None));
        if mode == "duplicate_focused" {
            sent(&commands, "Notify");
        } else {
            replay.key("Tab");
            sent(&replay.key("Enter"), "OpenCommandPaneNearPlugin");
        }
        replay.viewports();
    }
}

#[test]
fn new_agent_rust_plugin_matches_recorded_panel_hiding_and_focus() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "new_agent_actual_runtimes_hide_agents_panel_and_focus_created_pane",
    );
    let mut replay = replay(BTreeMap::new());
    let recorded = Event::PaneUpdate(PaneManifest {
        panes: std::collections::HashMap::from([(
            TabPosition::new(0),
            vec![
                PaneInfo {
                    id: PaneId::Plugin(PluginId::new(1)),
                    ..Default::default()
                },
                PaneInfo {
                    id: PaneId::Plugin(PluginId::new(20)),
                    process: PaneInfoProcess {
                        plugin_url: Some("yinz:agents".into()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ],
        )]),
    });
    // The recorded panel used Agents identity; the current host supplies container identity.
    let mut current = recorded.clone();
    if let Event::PaneUpdate(manifest) = &mut current {
        let pane = &mut manifest.panes.get_mut(&TabPosition::new(0)).unwrap()[1];
        pane.process.plugin_url = Some("file:/custom.scm".into());
        pane.pane_tabs = Some(serde_json::from_value(json!({
            "id":7, "pane_id":{"Plugin":20}, "active":0, "bar_focused":[], "overlay_group":true,
            "tabs":[{"descriptor":{"label":"Custom","location":"file:/custom.scm"},"plugin_id":20,"state":"Ready"}]
        })).unwrap());
    }
    replay.event_as(&recorded, current);
    replay.tabs(6);
    replay.key("Enter");
    replay.tabs(6);
    let commands = replay.key("Enter");
    assert_eq!(
        commands[1..],
        [
            json!({"HidePaneWithId":{"Plugin":20}}),
            json!({"FocusTerminalPane":[11,false,false]}),
            json!("CloseSelf"),
        ]
    );
}

#[test]
fn new_agent_rust_plugin_matches_recorded_hidden_sandbox_source() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "new_agent_actual_runtimes_duplicate_explicit_hidden_sandbox_source",
    );
    let fallback = responder();
    let lookup = move |command: &PluginCommand| {
        if !matches!(command, PluginCommand::GetPaneInfo(..)) {
            return fallback(command);
        }
        Some(json_reply(PaneInfo {
            id: PaneId::Terminal(TerminalId::new(7)),
            focus: PaneInfoFocus {
                is_suppressed: true,
                ..Default::default()
            },
            process: PaneInfoProcess {
                terminal_command: Some("codex".into()),
                cwd: Some("/sandbox/work".into()),
                target: yinz_types::command::PaneTarget::bubblewrap(std::path::Path::new(
                    "/sandbox",
                ))
                .unwrap(),
                ..Default::default()
            },
            ..Default::default()
        }))
    };
    let mut replay = Replay::new(from_pane_7("duplicate_focused"), Arc::new(lookup));
    let commands = replay.snapshot(json!({"panes":[],"activity":{},"manual_kinds":{}}));
    sent(&commands, "GetPaneInfo");
    let open = sent(&commands, "OpenCommandPaneNearPlugin");
    assert_eq!(open[0]["cwd"], "/sandbox/work");
    assert_eq!(open[0]["target"]["Bubblewrap"]["root"], "/sandbox");
}

#[test]
fn retired_provider_duplicate_canonical_kind() {
    use yinz_types::agent::provider::AgentProvider;
    for (kind, exe, aliases) in [
        ("", "", ""),
        ("helper", "distinct", "opencode"),
        ("helper", "/opt/bin/opencode", ""),
        ("opencode", "distinct", ""),
    ] {
        let mut plugin = Harness::start(
            NewAgent::new(launch::plan, launch::command_in_context),
            parent(),
        )
        .unwrap();
        let unit = || TypedReply::Unit(());
        plugin
            .expect(
                PluginCommand::Subscribe([EventType::AgentProvidersChanged].into()),
                unit(),
            )
            .unwrap();
        plugin
            .expect(
                PluginCommand::GetAgentProviders,
                TypedReply::AgentProviders(vec![]),
            )
            .unwrap();
        plugin
            .expect(
                PluginCommand::MessageToPlugin(MessageToPlugin::new("agent_subscribe")),
                unit(),
            )
            .unwrap();
        plugin
            .expect(
                PluginCommand::Subscribe(
                    [
                        EventType::Key,
                        EventType::Mouse,
                        EventType::TabUpdate,
                        EventType::PastedText,
                        EventType::Visible,
                        EventType::PaneUpdate,
                        EventType::ModeUpdate,
                    ]
                    .into(),
                ),
                unit(),
            )
            .unwrap();
        plugin
            .load(CLIENT, from_pane_7("duplicate_focused"), false)
            .unwrap();
        let mut provider = AgentProvider {
            kind: kind.into(),
            executable: exe.into(),
            ..Default::default()
        };
        if !aliases.is_empty() {
            provider.aliases.push(aliases.into());
        }
        provider.launch.args.push("--selected".into());
        plugin
            .expect(
                PluginCommand::GetAgentProviders,
                TypedReply::AgentProviders(if kind.is_empty() {
                    vec![]
                } else {
                    vec![provider]
                }),
            )
            .unwrap();
        if kind == "opencode" {
            let context = BTreeMap::from([
                ("agent_pane".into(), "true".into()),
                ("agent_agent_host_cwd".into(), "true".into()),
                ("agent_source_pane".into(), "terminal_7".into()),
                (
                    "agent_source_pane_ref".into(),
                    super::reference_trace::FIXTURE_PANE_REF.into(),
                ),
            ]);
            plugin
                .expect(
                    PluginCommand::OpenCommandPaneNearPlugin(
                        yinz_types::command::CommandToRun {
                            path: exe.into(),
                            args: vec!["--selected".into()],
                            cwd: Some("/work/topic".into()),
                            target: yinz_types::command::PaneTarget::Ssh {
                                host: "build-box".into(),
                            },
                            ..Default::default()
                        },
                        context,
                    ),
                    TypedReply::Launch(protocol::LaunchReply::NullableTerminal(Some(
                        TerminalId::new(12),
                    ))),
                )
                .unwrap();
            plugin
                .expect(
                    PluginCommand::FocusTerminalPane(TerminalId::new(12), false, false),
                    unit(),
                )
                .unwrap();
        } else {
            plugin
                .expect(
                    PluginCommand::Notify("Provider is unavailable".into(), None, None),
                    unit(),
                )
                .unwrap();
        }
        plugin.expect(PluginCommand::CloseSelf, unit()).unwrap();
        let mut payload = agent(None, Some("build-box"));
        payload["panes"][0]["detected"] = json!("opencode");
        plugin
            .pipe(
                CLIENT,
                PipeMessage::new(
                    PipeSource::Plugin(PluginId::new(2)),
                    "agent_snapshot",
                    &Some(payload.to_string()),
                    &None,
                    false,
                ),
            )
            .unwrap();
        plugin.verify().unwrap();
    }
}
