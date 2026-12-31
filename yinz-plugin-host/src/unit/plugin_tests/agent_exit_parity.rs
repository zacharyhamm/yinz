//! Replay the original agent-exit recordings against the Rust plugin.
use super::{
    builtin_reference::Reference,
    reference_trace::Scenario,
    runtime_parity::{assert_same_cells, cells},
};
use serde_json::{json, Value};
use std::{
    cell::Cell,
    collections::BTreeMap,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use yinz_builtins::agent_exit::AgentExit;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    v1, Actor, TypedReply,
};
use yinz_types::data::{Event, EventType, PluginCommand};

const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};
/// The context keys that name a command in the recordings and in the Rust plugin.
const RECORDED_KEY: &str = "__yinz_async";
const PLUGIN_KEY: &str = "agent-exit";

struct Replay {
    recording: Reference,
    plugin: Harness<AgentExit>,
    now: Rc<Cell<u64>>,
    project: Value,
    /// The ID of the latest Git command, in the recording and in the plugin.
    last_run: (Value, Value),
    /// Git commands that the plugin runs and the recording does not.
    added_runs: u64,
    /// The plugin waits for the listing that precedes its confirmation.
    rechecking: bool,
    /// Keys that the recording acted on after it had closed. The plugin ignores them.
    ignored_after_closing: usize,
}

impl Replay {
    fn new(configuration: Value, project: Option<Value>) -> Self {
        let mut replies = BTreeMap::from([
            (
                "GetPluginIds".into(),
                json!({"plugin_id":0,"client_id":1,"max_session_name_bytes":80}),
            ),
            ("GetPaneInfo".into(), Value::Null),
        ]);
        replies.extend(
            project
                .clone()
                .map(|reply| ("ProjectConfigRead".into(), reply)),
        );
        // The recorded reply predates these required fields. The plugin does not read them.
        let mut project = project.unwrap_or_default();
        if !project.is_null() {
            project["root"] = json!("/repo");
            project["source"] = Value::Null;
        }
        let mut recording = Reference::new(
            "agent-exit",
            configuration.clone(),
            Arc::new(Mutex::new(replies)),
        );
        recording.step(json!({"load":configuration}), 0);
        let now = Rc::new(Cell::new(0));
        let (start, time) = (Instant::now(), now.clone());
        let plugin = AgentExit::with_clock(move || start + Duration::from_millis(time.get()));
        let mut replay = Self {
            recording,
            plugin: Harness::start(plugin, parent()).unwrap(),
            now,
            project,
            last_run: Default::default(),
            added_runs: 0,
            rechecking: false,
            ignored_after_closing: 0,
        };
        // The plugin subscribes once. The recordings subscribe again before each command, and
        // predate the redraw on theme changes.
        let events = [
            EventType::Key,
            EventType::RunCommandResult,
            EventType::Timer,
            EventType::ModeUpdate,
        ];
        replay
            .plugin
            .expect(
                PluginCommand::Subscribe(events.into()),
                TypedReply::Unit(()),
            )
            .unwrap();
        replay.expect_recorded_commands();
        let configuration = serde_json::from_value(configuration).unwrap();
        replay.plugin.load(CLIENT, configuration, false).unwrap();
        replay.plugin.verify().unwrap();
        replay
    }

    fn recorded_commands(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.recording.commands)
            .into_iter()
            .map(|(command, client)| {
                assert_eq!(client, CLIENT.id);
                command
            })
            .filter(|command| {
                let Some(events) = command.get("Subscribe") else {
                    return true;
                };
                assert!(
                    ["Key", "RunCommandResult", "Timer"]
                        .iter()
                        .any(|event| *events == json!([event])),
                    "{events}"
                );
                false
            })
            .collect()
    }

    /// Script the recorded step's commands, in order, as the only ones the plugin may send.
    fn expect_recorded_commands(&mut self) {
        let commands = self.recorded_commands();
        self.expect_commands(commands);
    }

    fn expect_commands(&mut self, commands: Vec<Value>) {
        for mut command in commands {
            if let Some(run) = command.get_mut("RunCommand") {
                let context = run[3].as_object_mut().unwrap();
                let recorded = context.remove(RECORDED_KEY).unwrap();
                assert!(context.is_empty(), "{context:?}");
                let id: u64 = recorded.as_str().unwrap().parse().unwrap();
                self.last_run = (recorded, json!((id + self.added_runs).to_string()));
                context.insert(PLUGIN_KEY.into(), self.last_run.1.clone());
            }
            // Decoding makes the recorded `10` and the plugin's `10.0` seconds equal.
            let command: PluginCommand = serde_json::from_value(command).unwrap();
            let reply = match command {
                PluginCommand::ProjectConfigRead { .. } => {
                    TypedReply::ProjectConfig(serde_json::from_value(self.project.clone()).unwrap())
                },
                _ => TypedReply::Unit(()),
            };
            self.plugin.expect(command, reply).unwrap();
        }
    }

    fn step(&mut self, recorded: Value, event: Value) {
        let redraw = self
            .recording
            .step(json!({"update":recorded}), self.now.get());
        let commands = self.recorded_commands();
        let typed: Event = serde_json::from_value(event.clone()).unwrap();
        let position = |subcommand: &[&str]| {
            commands.iter().position(|command| {
                command["RunCommand"][0]
                    .as_array()
                    .is_some_and(|argv| argv[3..].iter().zip(subcommand).all(|(a, b)| a == b))
            })
        };
        let rechecks = matches!(typed, Event::Key(_)) && position(&["worktree", "list"]).is_some();
        let rechecked = std::mem::replace(&mut self.rechecking, rechecks);
        let render_requested = if let Some(fetch) = position(&["fetch"]) {
            // The recording fetched the base branch at once. The plugin first asks which branch
            // the local base stands for, because an alias of the worktree's own branch proves
            // nothing.
            let mut before = commands;
            let fetch_and_timeout = before.split_off(fetch);
            let resolve = [
                "/repo",
                "rev-parse",
                "--symbolic-full-name",
                "refs/heads/main",
            ];
            self.add_run(
                typed,
                before,
                &resolve,
                "refs/heads/main\n",
                fetch_and_timeout,
            )
        } else if rechecked || position(&["worktree", "remove"]).is_some() {
            // The plugin lists what the worktree ignores before it asks for the confirmation, and
            // again before it removes the worktree.
            let ignored = [
                "/repo/topic",
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
                "--no-empty-directory",
                "-z",
            ];
            self.add_run(typed, vec![], &ignored, "", commands)
        } else {
            self.expect_commands(commands);
            self.plugin.update(CLIENT, typed).unwrap().render_requested
        };
        self.plugin.verify().unwrap();
        assert_eq!(
            json!(render_requested),
            redraw,
            "update decision for {event}"
        );
    }

    /// On `event`, the plugin sends `before` and runs `git -C` with `args`, which the recording
    /// did not. It sends the rest of the recorded commands, `after`, once Git printed `stdout`.
    fn add_run(
        &mut self,
        event: Event,
        before: Vec<Value>,
        args: &[&str],
        stdout: &str,
        after: Vec<Value>,
    ) -> bool {
        self.expect_commands(before);
        self.added_runs += 1;
        let recorded: u64 = self.last_run.0.as_str().unwrap().parse().unwrap();
        let context = BTreeMap::from([(
            PLUGIN_KEY.to_owned(),
            (recorded + self.added_runs).to_string(),
        )]);
        let command = PluginCommand::RunCommand(
            ["git", "-C"]
                .iter()
                .chain(args)
                .map(|arg| arg.to_string())
                .collect(),
            BTreeMap::new(),
            "/".into(),
            context.clone(),
            Some(1_048_576),
            None,
        );
        self.plugin.expect(command, TypedReply::Unit(())).unwrap();
        let asked = self.plugin.update(CLIENT, event).unwrap().render_requested;
        self.plugin.verify().unwrap();
        let answer = Event::RunCommandResult(Some(0), stdout.into(), vec![], context);
        self.expect_commands(after);
        self.plugin.update(CLIENT, answer).unwrap().render_requested || asked
    }

    fn key(&mut self, key: &str) {
        let event = json!({"Key":{"bare_key":key,"key_modifiers":[]}});
        self.step(event.clone(), event);
    }

    /// The recording closed again on a key after it had closed. That would also close a pane
    /// that Enter just restarted, so the plugin must do nothing.
    fn key_after_closing(&mut self, key: &str, recorded: Value) {
        let event = json!({"Key":{"bare_key":key,"key_modifiers":[]}});
        let redraw = self.recording.step(json!({"update":event}), self.now.get());
        assert_eq!(redraw, json!(true));
        assert_eq!(json!(self.recorded_commands()), recorded);
        let event = serde_json::from_value(event).unwrap();
        let done = self.plugin.update(CLIENT, event).unwrap();
        self.plugin.verify().unwrap();
        assert!(!done.render_requested);
        self.ignored_after_closing += 1;
    }

    fn at(&mut self, milliseconds: u64) {
        self.now.set(milliseconds);
        self.step(json!({"Timer":0.0}), json!({"Timer":0.0}));
    }

    fn command_reply(&mut self, code: i32, stdout: &str, stderr: &str) {
        let result = |key: &str, id: &Value| {
            json!({"RunCommandResult":[
                code, stdout.as_bytes(), stderr.as_bytes(), {key: id}
            ]})
        };
        let (recorded, plugin) = &self.last_run;
        self.step(result(RECORDED_KEY, recorded), result(PLUGIN_KEY, plugin));
    }

    fn render(&mut self, rows: usize, columns: usize) -> String {
        let recorded = self
            .recording
            .step(json!({"render":[rows,columns]}), self.now.get());
        self.expect_recorded_commands();
        let done = self.plugin.render(CLIENT, rows, columns).unwrap();
        self.plugin.verify().unwrap();
        let Ok(v1::Value::Frame(frame)) = done.value else {
            panic!("missing frame: {done:?}")
        };
        let cells = |frame: &str| cells(frame, rows, columns, &Default::default());
        let actual = cells(&frame);
        assert_same_cells(
            &cells(recorded.as_str().unwrap()),
            &actual,
            &format!("{rows}x{columns}"),
        );
        actual.iter().flatten().map(|cell| cell.character).collect()
    }
}

#[test]
fn agent_exit_rust_plugin_matches_recorded_fallback_view() {
    let _scenario = Scenario::new("agent_exit_deno_steel_runtime_parity");
    let mut ignored = 0;
    for (configuration, closed_again) in [
        (json!({}), json!(["CloseSelf"])),
        (
            json!({"agent_pane_id":"7","agent_cwd":"/work","agent_target":"ssh"}),
            json!([{"CloseTerminalPane":7}, "CloseSelf"]),
        ),
    ] {
        let mut replay = Replay::new(configuration, None);
        for (rows, columns) in [(10, 80), (5, 30), (1, 10)] {
            replay.render(rows, columns);
        }
        replay.key("Enter");
        replay.key_after_closing("Esc", closed_again);
        ignored += replay.ignored_after_closing;
    }
    assert_eq!(
        ignored, 2,
        "only Esc after Enter may differ from the recordings"
    );
}

#[test]
fn agent_exit_rust_plugin_matches_recorded_checkout_cleanup() {
    let _scenario = Scenario::new("agent_exit_checkout_deno_steel_runtime_parity");
    for outcome in [
        "dirty", "unmerged", "merged", "changed", "partial", "timeout",
    ] {
        let mut replay = Replay::new(
            json!({
                "agent_pane_id":"7", "agent_cwd":"/repo/topic", "agent_target":"local",
            }),
            Some(json!({"config":{"default_branch":"main"},"error":null})),
        );
        let head = "0123456789012345678901234567890123456789";
        let listing = format!("worktree /repo\0HEAD {head}\0branch refs/heads/main\0\0worktree /repo/topic\0HEAD {head}\0branch refs/heads/topic\0\0");
        replay.command_reply(0, "/repo/topic\n", "");
        replay.command_reply(0, &listing, "");
        replay.render(24, 100);
        replay.key("Delete");
        replay.command_reply(0, &listing, "");
        replay.render(24, 100);
        replay.key("Delete");
        if outcome == "timeout" {
            replay.at(10_000);
        } else {
            replay.command_reply(128, "", "origin unavailable");
        }
        if outcome == "changed" {
            replay.command_reply(0, &listing.replace(head, &"1".repeat(40)), "");
        } else {
            replay.command_reply(0, &listing, "");
            let changes = if outcome == "dirty" {
                " M tracked.txt\n"
            } else {
                ""
            };
            replay.command_reply(0, changes, "");
            if outcome != "dirty" {
                let unmerged = matches!(outcome, "unmerged" | "timeout");
                replay.command_reply(0, if unmerged { head } else { "" }, "");
            }
            if matches!(outcome, "merged" | "partial") {
                replay.command_reply(0, "", "");
                let code = if outcome == "partial" { 128 } else { 0 };
                replay.command_reply(code, "", "branch changed concurrently");
            }
        }
        let text = replay.render(24, 100);
        if outcome == "merged" {
            assert!(text.contains("Worktree removed. Delete remaining branch?"));
        }
        assert_eq!(replay.ignored_after_closing, 0, "{outcome}");
    }
}
