//! Pipe messages without a destination, through the real plugin thread: a registered command
//! name reaches only its owner, and any other name is broadcast.
use super::*;
use std::path::Path;
use yinz_types::internal_ids::{PluginId, TabId};

const FIRST: ClientId = ClientId::new(1);
const SECOND: ClientId = ClientId::new(2);
const CLI: ClientId = ClientId::new(9);
const OWNER: PluginId = PluginId::new(0);
const OBSERVER: PluginId = PluginId::new(1);

struct Session {
    sender: SenderWithContext<PluginInstruction>,
    server: Watched<Vec<ServerInstruction>>,
    owner: PathBuf,
    observer: PathBuf,
    markers: std::cell::Cell<usize>,
    _directory: tempfile::TempDir,
    _teardown: teardown::Teardown,
}

fn shared() -> BTreeMap<String, String> {
    BTreeMap::from([("shared".into(), "true".into())])
}

impl Session {
    /// Two shared plugins created by the first of two clients. Only the first registers
    /// `pr.open`; the second registers `pr.other`.
    fn new() -> Self {
        Self::with("")
    }

    /// [`Self::new`], with `declarations` added to both manifests.
    fn with(declarations: &str) -> Self {
        let directory = tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let (sender, server_receiver, screen_receiver, teardown) =
            owned_server(Some(root.clone()), None);
        let server = Watched::new(vec![]);
        teardown.observe("server", log_until_disconnect(&server, server_receiver));
        let screen = Watched::new(vec![]);
        teardown.observe("screen", log_until_disconnect(&screen, screen_receiver));
        let stage = |name: &str, command: &str| {
            let dir = root.join(name);
            std::fs::create_dir(&dir).unwrap();
            let runner = std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap();
            yinz_test_support::link_executable(Path::new(&runner), &dir.join("peer"));
            std::fs::write(
                dir.join("plugin.kdl"),
                format!(
                    "runner \"exec\"\ncommand \"./peer\" \"manifest-commands\" \"one argument\"\n{declarations}\n"
                ),
            )
            .unwrap();
            std::fs::write(
                dir.join("commands.json"),
                format!(r#"[{{"name":"{command}","description":""}}]"#),
            )
            .unwrap();
            dir
        };
        let session = Self {
            sender,
            server,
            owner: stage("owner", "pr.open"),
            observer: stage("observer", "pr.other"),
            markers: Default::default(),
            _directory: directory,
            _teardown: teardown,
        };
        session.send(PluginInstruction::AddClient(FIRST));
        for dir in [&session.owner, &session.observer] {
            session.load(dir);
        }
        session.send(PluginInstruction::AddClient(SECOND));
        session.settle();
        assert_eq!(yinz_types::plugin_commands::owner("pr.open"), Some(OWNER));
        assert_eq!(
            yinz_types::plugin_commands::owner("pr.other"),
            Some(OBSERVER)
        );
        session
    }

    fn send(&self, instruction: PluginInstruction) {
        self.sender.send(instruction).unwrap();
    }

    fn load(&self, dir: &Path) {
        self.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
            should_float: None,
            should_be_open_in_place: false,
            close_replaced_pane: false,
            pane_title: None,
            run_plugin_or_alias: RunPluginOrAlias::RunPlugin(
                RunPlugin {
                    location: RunPluginLocation::File(dir.to_owned()),
                    ..Default::default()
                }
                .with_configuration(shared()),
            ),
            tab_id: Some(TabId::new(1)),
            pane_id_to_replace: None,
            client_id: FIRST,
            size: Size { rows: 10, cols: 80 },
            cwd: None,
            focused_plugin_id: None,
            skip_cache: false,
            should_focus_plugin: None,
            floating_pane_coordinates: None,
            completion_tx: None,
            overlay_placement: None,
        })));
    }

    fn cli(&self, pipe: &str, name: &str, plugin: Option<String>) {
        self.cli_for(FIRST, pipe, name, plugin, false);
    }

    /// A CLI pipe message that acts for `target`.
    fn cli_for(
        &self,
        target: ClientId,
        pipe: &str,
        name: &str,
        plugin: Option<String>,
        is_eof: bool,
    ) {
        let payload = (!is_eof).then(|| "cli".into());
        self.cli_pipe(target, pipe, name, plugin, payload);
    }

    /// A CLI pipe message without a payload is the end of the input.
    fn cli_pipe(
        &self,
        target: ClientId,
        pipe: &str,
        name: &str,
        plugin: Option<String>,
        payload: Option<String>,
    ) {
        self.send(PluginInstruction::CliPipe {
            focus_plugin: false,
            pipe_id: pipe.into(),
            name: name.into(),
            is_eof: payload.is_none(),
            payload,
            configuration: plugin.as_ref().map(|_| shared()),
            plugin,
            args: None,
            floating: None,
            pane_id_to_replace: None,
            pane_title: None,
            cwd: None,
            skip_cache: false,
            cli_client_id: CLI,
            target_client_id: target,
            source_pane_id: None,
        });
    }

    fn key(&self, client: ClientId, name: &str, target: Option<PluginId>, url: Option<String>) {
        self.send(PluginInstruction::KeybindPipe {
            key_origin: Some(client),
            name: name.into(),
            payload: Some("key".into()),
            configuration: url.as_ref().map(|_| shared()),
            plugin: url,
            args: None,
            floating: None,
            should_open_in_place: false,
            pane_id_to_replace: None,
            pane_title: None,
            cwd: None,
            skip_cache: false,
            cli_client_id: client,
            plugin_and_client_id: target.map(|id| (id, client)),
            notification_end: None,
        });
    }

    fn message(&self, name: &str, target: Option<PluginId>, url: Option<String>) {
        self.send(PluginInstruction::MessageFromPlugin {
            tooltip_source: None,
            source_plugin_id: OBSERVER,
            message: yinz_types::data::MessageToPlugin {
                plugin_config: url.as_ref().map(|_| shared()).unwrap_or_default(),
                plugin_url: url,
                destination_plugin_id: target,
                message_name: name.into(),
                message_payload: Some("plugin".into()),
                message_args: BTreeMap::new(),
                new_plugin_args: None,
                floating_pane_coordinates: None,
            },
        });
    }

    /// Send each plugin a directed marker and wait for both answers. A plugin handles its
    /// messages in order, so everything sent before this has been delivered or never will be.
    fn settle(&self) {
        let marker = self.markers.replace(self.markers.get() + 1);
        for id in [OWNER, OBSERVER] {
            let pipe = format!("marker-{marker}-{id}");
            self.cli(&pipe, "marker", Some(format!("plugin_{id}")));
            self.server
                .wait_until("the marker is handled", default_timeout(), |log| {
                    log.iter().find_map(|i| match i {
                        ServerInstruction::UnblockCliPipeInput(name) if *name == pipe => Some(()),
                        ServerInstruction::CliPipeError(name, error) if *name == pipe => {
                            panic!("{pipe}: {error}")
                        },
                        _ => None,
                    })
                });
        }
    }

    /// What `send` delivered to the owner and to the observer.
    fn delivered(&self, send: impl FnOnce(&Self)) -> [Vec<String>; 2] {
        let read = |dir: &Path| -> Vec<String> {
            let mut piped = logged(dir, "piped ");
            piped.retain(|line| !line.starts_with("marker "));
            piped
        };
        let before = [&self.owner, &self.observer].map(|dir| read(dir).len());
        send(self);
        self.settle();
        let [owner, observer] = [&self.owner, &self.observer].map(|dir| read(dir));
        [owner[before[0]..].to_vec(), observer[before[1]..].to_vec()]
    }
}

fn line(name: &str, private: bool, actor: ClientId, payload: &str) -> Vec<String> {
    vec![format!(
        "{name} private={private} actor={actor} payload=\"{payload}\""
    )]
}

#[test]
#[serial(plugin_tests)]
fn named_command_reaches_only_its_owner_from_every_route() {
    let session = Session::new();
    // The first client owns the shared instance, and the key acts for the one that pressed it.
    for client in [SECOND, FIRST] {
        assert_eq!(
            session.delivered(|s| s.key(client, "pr.open", None, None)),
            [line("pr.open", true, client, "key"), vec![]]
        );
    }
    assert_eq!(
        session.delivered(|s| s.cli("routed", "pr.open", None)),
        [line("pr.open", true, FIRST, "cli"), vec![]]
    );
    assert_eq!(
        session.delivered(|s| s.message("pr.open", None, None)),
        [line("pr.open", true, FIRST, "plugin"), vec![]]
    );
    assert_eq!(
        session.delivered(|s| s.message("pr.other", None, None)),
        [vec![], line("pr.other", true, FIRST, "plugin")]
    );
}

#[test]
#[serial(plugin_tests)]
fn named_command_routing_leaves_other_messages_unchanged() {
    let session = Session::new();
    let both = |payload| {
        let line = line("pr.unknown", false, FIRST, payload);
        [line.clone(), line]
    };
    // A broadcast is not narrowed to the pressing client, nor acts for it.
    assert_eq!(
        session.delivered(|s| s.key(SECOND, "pr.unknown", None, None)),
        both("key")
    );
    assert_eq!(
        session.delivered(|s| s.cli("broadcast", "pr.unknown", None)),
        both("cli")
    );
    assert_eq!(
        session.delivered(|s| s.message("pr.unknown", None, None)),
        both("plugin")
    );

    // An explicit destination wins over the owner of the name.
    let url = || Some(format!("file:{}", session.observer.display()));
    let id = Some(OBSERVER);
    let to_observer = |actor, payload| [vec![], line("pr.open", true, actor, payload)];
    assert_eq!(
        session.delivered(|s| s.key(SECOND, "pr.open", id, None)),
        to_observer(SECOND, "key")
    );
    assert_eq!(
        session.delivered(|s| s.message("pr.open", id, None)),
        to_observer(FIRST, "plugin")
    );
    assert_eq!(
        session.delivered(|s| s.cli("by-id", "pr.open", Some(format!("plugin_{OBSERVER}")))),
        to_observer(FIRST, "cli")
    );
    // The client a URL destination acts for is existing behavior and not under test.
    for route in ["key", "cli", "plugin"] {
        let [owner, observer] = session.delivered(|s| match route {
            "key" => s.key(FIRST, "pr.open", None, url()),
            "cli" => s.cli("by-url", "pr.open", url()),
            _ => s.message("pr.open", None, url()),
        });
        assert!(owner.is_empty(), "{route}: {owner:?}");
        assert_eq!(observer.len(), 1, "{route}: {observer:?}");
        assert!(
            observer[0].starts_with("pr.open private=true "),
            "{observer:?}"
        );
    }
}

/// The complete lines a plugin's peer logged that start with `prefix`, without it. The peer writes
/// a line in several pieces, so the last one can still lack its text or its end.
fn logged(dir: &Path, prefix: &str) -> Vec<String> {
    std::fs::read_to_string(dir.join("calls"))
        .unwrap()
        .split_inclusive('\n')
        .filter_map(|line| line.strip_suffix('\n')?.strip_prefix(prefix))
        .map(str::to_owned)
        .collect()
}

#[test]
fn named_command_log_leaves_out_the_line_being_written() {
    let directory = tempdir().unwrap();
    let written = |text: &str| {
        std::fs::write(directory.path().join("calls"), text).unwrap();
        logged(directory.path(), "result ")
    };
    assert!(written("call 1\nresult ").is_empty());
    assert!(written("call 1\nresult {}").is_empty());
    assert_eq!(written("call 1\nresult {}\n"), ["{}"]);
    assert_eq!(written("result {}\nresult "), ["{}"]);
}

#[test]
#[serial(plugin_tests)]
fn named_command_call_acts_for_the_client_routing_chose() {
    let session = Session::new();
    let by_id = |id: PluginId| Some(format!("plugin_{id}"));
    // The first client owns the instance. With nobody attached, routing names the CLI connection.
    let calls = [
        (SECOND, "by-name", None, SECOND),
        (SECOND, "by-id", by_id(OWNER), SECOND),
        (CLI, "detached", by_id(OWNER), FIRST),
    ];
    let count = calls.len();
    for (target, pipe, plugin, actor) in calls {
        assert_eq!(
            session.delivered(|s| s.cli_for(target, pipe, "pr.open", plugin, false)),
            [line("pr.open", true, actor, "cli"), vec![]]
        );
    }
    assert_eq!(logged(&session.owner, "call ").len(), count);

    // None of these is a call, and none acts for the target.
    assert_eq!(
        session.delivered(|s| s.cli_for(SECOND, "unknown", "pr.unknown", None, false))[0],
        line("pr.unknown", false, FIRST, "cli")
    );
    assert_eq!(
        session.delivered(|s| s.cli_for(SECOND, "other", "pr.open", by_id(OBSERVER), false))[1],
        line("pr.open", true, FIRST, "cli")
    );
    assert_eq!(
        session.delivered(|s| s.cli_for(SECOND, "by-name", "pr.open", None, true))[0],
        [format!("pr.open private=true actor={FIRST} payload=null")]
    );
    session.key(SECOND, "pr.open", None, None);
    session.message("pr.open", None, None);
    session.settle();
    assert_eq!(logged(&session.owner, "call ").len(), count);
    assert!(logged(&session.observer, "call ").is_empty());
}

/// Nothing is sent to the provider after it exits, so only the host's own check can notice.
#[test]
#[serial(plugin_tests)]
fn named_command_call_stops_when_the_idle_provider_exits() {
    let session = Session::new();
    session.cli("held", "pr.open", None);
    // The marker is answered after the call's hook returned, so no host call is in flight.
    session.settle();
    assert_eq!(logged(&session.owner, "call ").len(), 1);
    let before = std::fs::read_to_string(session.owner.join("calls")).unwrap();
    assert!(
        before.lines().last().unwrap().starts_with("piped marker "),
        "{before}"
    );
    let outcomes = |log: &Vec<ServerInstruction>| -> Vec<String> {
        log.iter()
            .filter_map(|i| match i {
                ServerInstruction::CliPipeError(name, error) if name == "held" => {
                    Some(error.clone())
                },
                ServerInstruction::CliPipeOutput(name, _)
                | ServerInstruction::UnblockCliPipeInput(name)
                    if name == "held" =>
                {
                    panic!("the held call was released")
                },
                _ => None,
            })
            .collect()
    };
    assert!(outcomes(&session.server.lock()).is_empty());
    let pid: i32 = logged(&session.owner, "pid ")[0].parse().unwrap();
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();
    let error = session
        .server
        .wait_until("the held call stops", default_timeout(), |log| {
            outcomes(log).pop()
        });
    assert!(
        error.starts_with("stopped: ") && error.ends_with("the outcome is unknown"),
        "{error}"
    );
    assert_eq!(outcomes(&session.server.lock()).len(), 1);
    assert_eq!(
        std::fs::read_to_string(session.owner.join("calls")).unwrap(),
        before
    );
}

const PERMISSION: &str = r#"permissions "MessageAndLaunchOtherPlugins""#;

/// A payload that makes the peer call `calls`, each an ID, a name and a payload, and then answer
/// with `result`.
fn script(calls: &[(&str, &str, String)], result: serde_json::Value) -> String {
    let calls: Vec<_> = calls
        .iter()
        .map(|(id, name, payload)| serde_json::json!({"id":id,"name":name,"payload":payload}))
        .collect();
    serde_json::json!({ "calls": calls, "result": result }).to_string()
}

fn answer(result: serde_json::Value) -> String {
    script(&[], result)
}

impl Session {
    /// Make the owner of `pr.open` call other commands, for the second client.
    fn owner_calls(&self, pipe: &str, calls: &[(&str, &str, String)]) {
        let payload = script(calls, serde_json::json!({"Ok":"started"}));
        self.cli_pipe(SECOND, pipe, "pr.open", None, Some(payload));
    }

    /// The results a plugin received, once there are `count`. One more after that fails.
    fn results(&self, dir: &Path, count: usize) -> Vec<serde_json::Value> {
        wait_for_lines(dir, "result ", count);
        // Whatever the plugins still had to send or handle has arrived after two rounds.
        self.settle();
        self.settle();
        let results = logged(dir, "result ");
        assert_eq!(results.len(), count, "{results:?}");
        results
            .iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

/// The peer writes its log from another process, so there is nothing to subscribe to.
fn wait_for_lines(dir: &Path, prefix: &str, count: usize) {
    let deadline = std::time::Instant::now() + default_timeout();
    while logged(dir, prefix).len() < count {
        assert!(
            std::time::Instant::now() < deadline,
            "{prefix:?} was not logged {count} times: {}",
            std::fs::read_to_string(dir.join("calls")).unwrap()
        );
        std::thread::yield_now();
    }
}

/// A wait on the caller's executor thread would stop both plugins for good.
#[test]
#[serial(plugin_tests)]
fn named_command_plugins_on_one_thread_call_each_other_with_the_same_id() {
    let _restore = super::headless::one_executor_thread();
    let session = Session::with(PERMISSION);
    let back = answer(serde_json::json!({"Ok":"from the owner"}));
    let there = script(
        &[("same", "pr.open", back)],
        serde_json::json!({"Ok":"from the observer"}),
    );
    session.owner_calls("mutual", &[("same", "pr.other", there)]);
    let result = |text| [serde_json::json!({"id":"same","result":{"Ok":text}})];
    assert_eq!(
        session.results(&session.owner, 1),
        result("from the observer")
    );
    assert_eq!(
        session.results(&session.observer, 1),
        result("from the owner")
    );

    // The provider sees who called, and an ID that the host made.
    assert_eq!(
        logged(&session.owner, "caller "),
        [
            r#"{"Cli":"mutual"}"#.to_owned(),
            format!(r#"{{"Plugin":{OBSERVER}}}"#)
        ]
    );
    assert_eq!(
        logged(&session.observer, "caller "),
        [format!(r#"{{"Plugin":{OWNER}}}"#)]
    );
    let mut ids = logged(&session.owner, "call ");
    ids.extend(logged(&session.observer, "call "));
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 3, "{ids:?}");
    assert!(ids.iter().all(|id| !id.starts_with("same ")), "{ids:?}");
    // The first client owns both instances, and the second one started this.
    for (dir, name, count) in [
        (&session.owner, "pr.open", 2),
        (&session.observer, "pr.other", 1),
    ] {
        let lines = logged(dir, &format!("piped {name} "));
        assert_eq!(lines.len(), count);
        for line in lines {
            assert!(
                line.starts_with(&format!("private=true actor={SECOND} ")),
                "{line}"
            );
        }
    }
}

#[test]
#[serial(plugin_tests)]
fn named_command_plugin_calls_itself_and_hears_why_a_call_failed() {
    let session = Session::with(PERMISSION);
    let [_, observed] = session.delivered(|session| {
        session.owner_calls(
            "several",
            &[
                ("self", "pr.open", answer(serde_json::json!({"Ok":"mine"}))),
                ("missing", "pr.unknown", "text".into()),
                (
                    "failed",
                    "pr.other",
                    answer(serde_json::json!({"Err":"no such request"})),
                ),
            ],
        );
        let results = session.results(&session.owner, 3);
        let result = |id: &str| {
            &results
                .iter()
                .find(|result| result["id"] == id)
                .unwrap_or_else(|| panic!("{id}: {results:?}"))["result"]
        };
        assert_eq!(*result("self"), serde_json::json!({"Ok":"mine"}));
        assert_eq!(
            *result("failed"),
            serde_json::json!({"Err":{"kind":"failed","message":"no such request"}})
        );
        let missing = &result("missing")["Err"];
        assert_eq!(missing["kind"], "not_found");
        assert!(missing["message"].as_str().unwrap().contains("pr.unknown"));
    });
    // The unknown name was not broadcast.
    assert_eq!(observed.len(), 1, "{observed:?}");
    assert!(observed[0].starts_with("pr.other "), "{observed:?}");
}

#[test]
#[serial(plugin_tests)]
fn named_command_plugin_call_without_permission_is_refused() {
    let session = Session::new();
    let [_, observed] =
        session.delivered(|s| s.owner_calls("refused", &[("a", "pr.other", "text".into())]));
    let called = logged(&session.owner, "called ");
    assert_eq!(called.len(), 1);
    assert!(
        called[0].starts_with(r#""a" refused: "#)
            && called[0].contains("MessageAndLaunchOtherPlugins"),
        "{called:?}"
    );
    assert!(observed.is_empty(), "{observed:?}");
    assert!(session.results(&session.owner, 0).is_empty());
}

#[test]
#[serial(plugin_tests)]
fn named_command_plugin_call_stops_when_the_idle_provider_exits() {
    let session = Session::with(PERMISSION);
    session.owner_calls("start", &[("held", "pr.other", "wait".into())]);
    wait_for_lines(&session.observer, "call ", 1);
    // A silent provider that runs gives no result.
    assert!(session.results(&session.owner, 0).is_empty());
    let pid: i32 = logged(&session.observer, "pid ")[0].parse().unwrap();
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();
    wait_for_lines(&session.owner, "result ", 1);
    let results = logged(&session.owner, "result ");
    let result: serde_json::Value = serde_json::from_str(&results[0]).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(result["id"], "held");
    let error = &result["result"]["Err"];
    assert_eq!(error["kind"], "stopped");
    assert!(error["message"]
        .as_str()
        .unwrap()
        .ends_with("the outcome is unknown"));
}

#[test]
#[serial(plugin_tests)]
fn named_command_plugin_call_result_never_reaches_a_replacement() {
    let session = Session::with(PERMISSION);
    session.owner_calls("start", &[("same", "pr.other", "wait".into())]);
    wait_for_lines(&session.observer, "call ", 1);
    session.send(PluginInstruction::ReloadPluginWithId(OWNER));
    wait_for_lines(&session.owner, "commands set", 2);
    session.settle();

    // The provider answers the call of the old instance.
    let call = logged(&session.observer, "call ")[0]
        .split_once(' ')
        .unwrap()
        .0
        .to_owned();
    let late = serde_json::json!({"call":call,"result":{"Ok":"late"}}).to_string();
    session.cli_pipe(
        FIRST,
        "answer",
        "answer",
        Some(format!("plugin_{OBSERVER}")),
        Some(late),
    );
    assert!(session.results(&session.owner, 0).is_empty());

    // The replacement gets its own result for the same ID.
    session.owner_calls(
        "again",
        &[(
            "same",
            "pr.other",
            answer(serde_json::json!({"Ok":"current"})),
        )],
    );
    assert_eq!(
        session.results(&session.owner, 1),
        [serde_json::json!({"id":"same","result":{"Ok":"current"}})]
    );
}
