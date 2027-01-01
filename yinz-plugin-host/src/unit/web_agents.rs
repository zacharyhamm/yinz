use super::*;
use std::thread;
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_types::{
    agent::{AgentInfo, AgentSource, AgentState},
    data::{PaneInfo, PaneInfoProcess},
    internal_ids::TerminalId,
    pane_id::PaneId,
};

pub(crate) fn handle(
    input: &str,
    can_read_pane_metadata: bool,
    client: ClientId,
    senders: &ThreadSenders,
    data: &DataAccess,
) -> Value {
    let call = AgentViewCall {
        plugin_id: crate::PluginId::new(1),
        generation: None,
        id: "test".into(),
        client,
        request: input.into(),
        can_read_pane_metadata,
    };
    super::handle(&call, &Default::default(), senders, data)
}

#[test]
fn file_preview_reads_bounded_text_inside_the_run_directory() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("work");
    std::fs::create_dir(&cwd).unwrap();
    let file = cwd.join("notes.txt");
    std::fs::write(&file, "<b>plain text</b>\n").unwrap();
    for path in [Path::new("./notes.txt"), file.as_path()] {
        assert_eq!(
            file_preview(&cwd, path).unwrap(),
            json!({"text": "<b>plain text</b>\n", "truncated": false})
        );
    }
    let other = temp.path().join("outside.txt");
    std::fs::write(&other, "outside").unwrap();
    std::os::unix::fs::symlink(&other, cwd.join("link.txt")).unwrap();
    std::os::unix::fs::symlink(temp.path(), cwd.join("outside")).unwrap();
    for path in [
        Path::new("../outside.txt"),
        Path::new("link.txt"),
        Path::new("outside/outside.txt"),
        Path::new("."),
        other.as_path(),
    ] {
        assert_eq!(file_preview(&cwd, path).unwrap_err().code, "not_found");
    }
    std::fs::write(&file, [0, 255]).unwrap();
    assert_eq!(file_preview(&cwd, &file).unwrap_err().code, "invalid");

    let prefix = "a".repeat(MAX_FILE_PREVIEW_BYTES - 1);
    std::fs::write(&file, format!("{prefix}émore")).unwrap();
    assert_eq!(
        file_preview(&cwd, &file).unwrap(),
        json!({"text": prefix, "truncated": true})
    );
}

#[test]
fn file_preview_rejects_symlinks_in_the_recorded_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let original = root.join("original");
    let moved = root.join("moved");
    let nested = original.join("work");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(original.join("notes.txt"), "original").unwrap();
    std::fs::write(nested.join("notes.txt"), "nested").unwrap();

    std::fs::rename(&original, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &original).unwrap();
    for cwd in [&original, &nested] {
        for path in [Path::new("notes.txt"), &cwd.join("notes.txt")] {
            assert_eq!(file_preview(cwd, path).unwrap_err().code, "not_found");
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn file_preview_accepts_macos_aliases_in_roots_and_references() {
    for alias in ["/tmp", "/var/tmp"] {
        let temp = tempfile::tempdir_in(alias).unwrap();
        let aliased = Path::new(alias).join(temp.path().file_name().unwrap());
        let cwd = aliased.canonicalize().unwrap();
        assert_ne!(aliased, cwd);
        let file = cwd.join("notes.txt");
        std::fs::write(&file, "notes").unwrap();
        for root in [&cwd, &aliased] {
            for path in [Path::new("notes.txt"), &file, &aliased.join("notes.txt")] {
                assert_eq!(
                    file_preview(root, path).unwrap(),
                    json!({"text": "notes", "truncated": false})
                );
            }
        }
        std::os::unix::fs::symlink(&file, cwd.join("link.txt")).unwrap();
        assert_eq!(
            file_preview(&cwd, &aliased.join("link.txt"))
                .unwrap_err()
                .code,
            "not_found"
        );
    }
}

#[test]
fn run_file_preview_requires_a_checkout_directory_for_bubblewrap() {
    use agent_proto::{
        agents::{rows, AgentRun, RunOutcome},
        store,
    };
    use yinz_types::plugin_data::REV_ABSENT;

    let (temp, data) = data();
    let root = temp.path().canonicalize().unwrap();
    let checkout = root.join("checkout");
    let inside = checkout.join("work");
    let outside = root.join("checkout-private");
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(inside.join("notes.txt"), "checkout notes").unwrap();
    std::fs::write(outside.join("notes.txt"), "unrelated host notes").unwrap();
    let context = crate::test_env::test_context();
    let senders = ThreadSenders {
        context: Some(context.clone()),
        ..Default::default()
    };
    for (id, cwd, environment) in [
        ("inside", &inside, checkout.to_str().unwrap()),
        ("outside", &outside, checkout.to_str().unwrap()),
        ("invalid-environment", &inside, "/"),
        ("empty-environment", &inside, ""),
    ] {
        let run = AgentRun {
            id: id.into(),
            pane_id: 7,
            yinz_session_name: "stored".into(),
            host_id: context.host_id().clone(),
            origin_run_id: None,
            previous_run_id: None,
            start_cwd: None,
            session_id: id.into(),
            kind: "codex".into(),
            cwd: Some(cwd.to_str().unwrap().into()),
            host: None,
            settings: Default::default(),
            bubblewrap: Some(environment.into()),
            started_at_ms: 100,
            ended_at_ms: Some(200),
            outcome: RunOutcome::Completed,
            revision: 1,
            summarized_revision: 0,
            summary: None,
            entries: vec![],
        };
        data.plugin_data()
            .apply(store::SHARED, &rows::run_mutations(&run, REV_ABSENT))
            .unwrap();
    }
    let preview = |id| run_file(&senders, &data, id, "notes.txt");
    assert_eq!(
        preview("inside").unwrap(),
        json!({"text": "checkout notes", "truncated": false})
    );
    for id in ["outside", "invalid-environment", "empty-environment"] {
        assert_eq!(preview(id).unwrap_err().code, "not_found", "{id}");
    }
}

fn data() -> (tempfile::TempDir, DataAccess) {
    let directory = tempfile::tempdir().unwrap();
    let data = DataAccess::sqlite(directory.path());
    for def in project_data::store::shared_defs() {
        data.plugin_data()
            .define_entity(project_data::store::SHARED, "test", &def, false)
            .unwrap();
    }
    (directory, data)
}
fn registered_launch_project() -> (tempfile::TempDir, DataAccess) {
    use crate::yinz_exports::launch_transaction::tests::repository;
    use project_data::{projects, store};

    let (root, data, _) = repository();
    for def in store::shared_defs() {
        data.plugin_data()
            .define_entity(store::SHARED, "test", &def, false)
            .unwrap();
    }
    let project = projects::validate("launch-project", root.path().to_str().unwrap()).unwrap();
    data.plugin_data()
        .apply(store::SHARED, &[projects::to_mutation(&project)])
        .unwrap();
    (root, data)
}

fn launch_request(kind: &str) -> String {
    json!({
        "op": "launch",
        "submission_id": format!("{}.web-launch", yinz_bus::agent_launch::server_instance()),
        "project": "launch-project",
        "kind": kind,
        "checkout": {"type":"new", "branch":"agent-work"},
    })
    .to_string()
}

#[test]
fn web_agents_launch_pins_the_provider_at_reservation_and_replays_the_receipt() {
    use crate::yinz_exports::launch_transaction::tests::Host;
    use yinz_types::agent::provider::{self, AgentLaunch, AgentProvider};

    const OWNER: u64 = 781;
    const KIND: &str = "web-race-provider";
    for replace in [true, false] {
        let (_root, data) = registered_launch_project();
        let original = AgentProvider {
            kind: KIND.into(),
            executable: "/opt/yinz-test/original-agent".into(),
            aliases: vec!["web-race-alias".into()],
            launch: AgentLaunch {
                args: vec!["--original".into(), "original value".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        provider::register(OWNER, original.clone()).unwrap();
        let host = Host::with_reservation(move || {
            // PTY has admitted the reservation and has yet to acknowledge it to the host.
            if replace {
                provider::register(
                    OWNER,
                    AgentProvider {
                        executable: "/opt/yinz-test/replacement-agent".into(),
                        launch: AgentLaunch {
                            args: vec!["--replacement".into()],
                            ..Default::default()
                        },
                        ..original
                    },
                )
                .unwrap();
            } else {
                assert!(provider::unregister_owner(OWNER));
            }
        });

        let request = launch_request(KIND);
        let first = handle(&request, true, ClientId::new(1), &host.senders, &data);
        assert_eq!(first["ok"]["kind"], KIND, "{first}");
        assert_eq!(first["ok"]["pane_id"], "terminal_0", "{first}");
        let retry = handle(&request, true, ClientId::new(1), &host.senders, &data);
        assert_eq!(retry, first);
        let commands = host.commands.lock();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].command.to_str(), Some("env"));
        assert_eq!(
            commands[0].args,
            [
                &format!("{}=1", yinz_types::agent::AGENT_PANE_ENV),
                "/opt/yinz-test/original-agent",
                "--original",
                "original value",
            ]
        );
        assert_eq!(host.senders.launches.gates.lock().unwrap().len(), 1);
        assert_eq!(provider::unregister_owner(OWNER), replace);
    }
}

#[test]
fn web_agents_launch_rejects_unknown_kinds_before_reserving_and_starts_builtins() {
    use crate::yinz_exports::launch_transaction::tests::Host;

    let (_root, data) = registered_launch_project();
    let host = Host::new(false, true, false);
    let rejected = handle(
        &launch_request("web-unknown-provider"),
        true,
        ClientId::new(1),
        &host.senders,
        &data,
    );
    assert_eq!(
        rejected["error"],
        json!({"code":"invalid", "message":"Choose an offered provider"})
    );
    assert!(host.senders.launches.gates.lock().unwrap().is_empty());
    assert!(host.commands.lock().is_empty());

    let (_root, data) = registered_launch_project();
    let host = Host::new(false, true, false);
    let started = handle(
        &launch_request("cursor"),
        true,
        ClientId::new(1),
        &host.senders,
        &data,
    );
    assert_eq!(started["ok"]["kind"], "cursor", "{started}");
    assert_eq!(started["ok"]["pane_id"], "terminal_0", "{started}");
    let commands = host.commands.lock();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].command.to_str(), Some("env"));
    assert_eq!(
        commands[0].args,
        [
            &format!("{}=1", yinz_types::agent::AGENT_PANE_ENV),
            "cursor-agent"
        ]
    );
}

#[test]
fn web_agents_launch_conflicts_with_cli_in_either_order_and_recovers_its_own_receipt() {
    use crate::yinz_exports::launch_transaction::{launch, tests::Host};
    use yinz_types::agent::{
        control::AgentPlacement,
        launch::{LaunchOutcome, LaunchRequest},
        AgentSpawnSpec,
    };

    for placement in [AgentPlacement::Automatic, AgentPlacement::NewTab(None)] {
        for web_first in [false, true] {
            let (root, data) = registered_launch_project();
            let host = Host::new(false, true, false);
            let client = ClientId::new(1);
            let request = launch_request("codex");
            let web = || handle(&request, true, client, &host.senders, &data);
            let cli = || {
                launch(
                    format!("{}.web-launch", yinz_bus::agent_launch::server_instance()),
                    LaunchRequest {
                        placement: placement.clone(),
                        spec: AgentSpawnSpec {
                            kind: Some("codex".into()),
                            branch: Some("agent-work".into()),
                            ..Default::default()
                        },
                        project: Some("launch-project".into()),
                        cwd: None,
                        remote_host: None,
                        new_project: None,
                        metadata: Default::default(),
                    },
                    client,
                    &host.senders,
                    &data,
                )
                .launch
                .unwrap()
            };
            if web_first {
                let original = web();
                assert_eq!(original["ok"]["pane_id"], "terminal_0");
                assert_eq!(cli().outcome, LaunchOutcome::Conflict);
                assert_eq!(web(), original);
            } else {
                let original = cli();
                assert_eq!(original.outcome, LaunchOutcome::Started);
                assert_eq!(web()["error"]["code"], "launch_conflict");
                assert_eq!(cli(), original);
            }
            assert_eq!(host.commands.lock().len(), 1);
            assert_eq!(host.senders.launches.gates.lock().unwrap().len(), 1);
            assert!(root.path().join(".worktrees/agent-work/.git").is_file());
            assert!(!root.path().join(".worktrees/agent-work-2").exists());
        }
    }
}

#[test]
fn web_agents_source_launch_replays_lookup_errors() {
    use crate::yinz_exports::launch_transaction::tests::Host;

    for op in ["dupe", "fork"] {
        for (expected, missing_reference) in [
            ("target_changed", false),
            ("target_changed", true),
            ("unavailable", false),
        ] {
            let (_dir, data) = data();
            let host = Host::new(false, true, false);
            host.senders.session.set("source-session".into());
            let mut senders = host.senders.clone();
            let (tx, rx) = channels::unbounded();
            senders.to_screen = Some(SenderWithContext::new(tx));
            let source = live("source-session", AgentState::Idle, true);
            let mut request = json!({"op": op, "submission_id": format!("{}.lookup", yinz_bus::agent_launch::server_instance()),
                "agent":{"id":source.id, "kind":"codex", "session_id":"conversation"}});
            if op == "fork" {
                request["kind"] = json!("cursor");
            }
            let request = request.to_string();
            thread::scope(|scope| {
                let first =
                    scope.spawn(|| handle(&request, true, ClientId::new(1), &senders, &data));
                let (ScreenInstruction::WebLiveAgents { reply }, _) =
                    rx.recv_timeout(Duration::from_secs(10)).unwrap()
                else {
                    panic!("expected a source lookup");
                };
                if expected == "target_changed" {
                    reply
                        .send(if missing_reference {
                            vec![source]
                        } else {
                            vec![]
                        })
                        .unwrap();
                }
                // Holding the sender open without a snapshot exercises the real timeout.
                assert_eq!(first.join().unwrap()["error"]["code"], expected);
                assert_eq!(
                    handle(&request, true, ClientId::new(1), &senders, &data)["error"]["code"],
                    expected
                );
                assert!(rx.try_recv().is_err(), "replay requested another snapshot");
            });
            assert!(host.commands.lock().is_empty());
        }
    }
}

#[test]
fn web_agents_source_launch_revalidates_the_transport_and_replays_the_change() {
    use crate::yinz_exports::launch_transaction::tests::Host;
    use yinz_bus::os_input_output::{TerminalSource, TerminalSourceRef};

    for op in ["dupe", "fork"] {
        let (dir, data) = data();
        let host = Host::new(false, true, false);
        host.senders.session.set("source-session".into());
        let mut source = live("source-session", AgentState::Idle, true);
        source.pane.process.cwd = Some(dir.path().to_str().unwrap().into());
        let PaneId::Terminal(terminal_id) = source.pane.id else {
            panic!("expected a terminal source");
        };
        source.terminal_source = Some(TerminalSource {
            terminal_id,
            reference: TerminalSourceRef::new_opaque(),
        });
        let mut replacement = source.clone();
        replacement.terminal_source.as_mut().unwrap().reference = TerminalSourceRef::new_opaque();
        let mut request = json!({"op":op,"submission_id":format!("{}.changed", yinz_bus::agent_launch::server_instance()),
            "agent":{"id":source.id,"kind":"codex","session_id":"conversation"}});
        if op == "fork" {
            request["kind"] = json!("cursor");
        }
        let request = request.to_string();
        let (tx, rx) = channels::unbounded();
        thread::scope(|scope| {
            let destination = &host.senders;
            scope.spawn(move || {
                let mut snapshots = [vec![source], vec![replacement]].into_iter();
                while let Ok((instruction, _)) = rx.recv() {
                    match instruction {
                        ScreenInstruction::WebLiveAgents { reply } => {
                            reply.send(snapshots.next().unwrap()).unwrap();
                        },
                        ScreenInstruction::ResolveAgentTab { .. } => {
                            panic!(
                                "a source launch must resolve its pane directly during placement"
                            );
                        },
                        other => destination.send_to_screen(other).unwrap(),
                    }
                }
                assert_eq!(snapshots.len(), 0);
            });
            let mut senders = host.senders.clone();
            senders.to_screen = Some(SenderWithContext::new(tx));
            let first = handle(&request, true, ClientId::new(1), &senders, &data);
            assert_eq!(first["error"]["code"], "target_changed", "{first}");
            let replay = handle(&request, true, ClientId::new(1), &senders, &data);
            assert_eq!(replay["error"]["code"], "target_changed", "{replay}");
        });
        assert!(host.commands.lock().is_empty());
    }
}

#[test]
fn web_agents_launch_status_rejects_reused_pane_with_same_conversation() {
    use crate::yinz_exports::launch_transaction::{status, tests::Host};
    use yinz_bus::agent_launch::{server_instance, LaunchGate};
    use yinz_types::agent::launch::{LaunchOutcome, WorkerDisposition};

    let (_root, data) = registered_launch_project();
    let host = Host::new(false, true, false);
    let session = "launch-session";
    host.senders.session.set(session.into());
    let client = ClientId::new(1);
    let request = launch_request("codex");
    let submission = serde_json::from_str::<Value>(&request).unwrap();
    let submission_id = submission["submission_id"].as_str().unwrap();
    let started = handle(&request, true, client, &host.senders, &data);
    let receipt = status(submission_id, &host.senders, &data).launch.unwrap();
    let pane_id = receipt.spawned.unwrap().pane_id;
    let PaneId::Terminal(terminal) = pane_id else {
        panic!("expected a launched terminal, got {pane_id}");
    };
    assert_eq!(
        started["ok"],
        json!({"session":session, "pane_id":pane_id.to_string(), "kind":"codex"})
    );

    let mut row = live(session, AgentState::Idle, true);
    row.pane.id = pane_id;
    row.id = format!("live:{session}:{}", terminal.get());
    let agent = json!({"id":row.id, "kind":"codex", "session_id":"conversation"});
    let verification = json!({"op":"launch_status", "submission_id":submission_id, "agent":agent});
    let verify = || {
        with_snapshot_from(
            verification.clone(),
            vec![row.clone()],
            &data,
            true,
            host.senders.clone(),
        )
    };
    assert_eq!(
        verify()["ok"],
        json!({"session":session, "pane_id":pane_id.to_string(), "agent":agent})
    );

    // A different launch reuses the pane and resumes the same conversation.
    let replacement = Arc::new(LaunchGate::new(
        format!("{}.replacement", server_instance()),
        false,
    ));
    replacement.allocated(terminal);
    host.senders
        .launches
        .gates
        .lock()
        .unwrap()
        .insert(terminal, replacement);
    let original = status(submission_id, &host.senders, &data).launch.unwrap();
    assert_eq!(original.outcome, LaunchOutcome::Started);
    assert_eq!(original.disposition, WorkerDisposition::Available);
    assert_eq!(original.spawned.unwrap().pane_id, pane_id);
    assert_eq!(verify()["error"]["code"], "target_changed");
}

pub(crate) fn live(session: &str, state: AgentState, current_session: bool) -> WebLiveAgent {
    let id = format!("live:{session}:7");
    let pane = PaneInfo {
        id: PaneId::Terminal(TerminalId::new(7)),
        title: "task".into(),
        process: PaneInfoProcess {
            agent: Some(AgentInfo {
                kind: "codex".into(),
                state,
                source: AgentSource::Reported,
                detail: None,
                waiting_on: Some("approve".into()),
                wait_reason: None,
                wait_needs_a_person: true,
                cwd: None,
                session_id: Some("conversation".into()),
                run_id: Some("run".into()),
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    WebLiveAgent {
        local_tab: None,
        tab_group_session: session.into(),
        tab_group: Some(yinz_types::tab_bar::TabGroupInfo {
            id: 0,
            name: format!("Group for {session}"),
        }),
        id: id.clone(),
        session: session.into(),
        current_session,
        peer_instance: (!current_session).then(|| uuid::Uuid::new_v4().to_string()),
        pane,
        terminal_source: None,
        metadata: BTreeMap::from([("state".into(), state.to_string().to_lowercase())]),
        run: Some("run".into()),
        label_source: palette::AgentLabelSource {
            id,
            host: None,
            cwd: None,
            run: None,
        },
        provider: "codex".into(),
        activity: "task".into(),
        host: None,
        pane_label: "7".into(),
        glyph: "!",
        status: "needs input",
        focused: false,
        selectable: true,
        suppressed: false,
        usage_unavailable: (!current_session)
            .then_some("Quota unavailable for peer-session agents"),
        details: "live details".into(),
        header: yinz_bus::web::WebLiveHeader {
            name: "live task".into(),
            ..Default::default()
        },
    }
}
fn with_snapshot(input: Value, agents: Vec<WebLiveAgent>, data: &DataAccess) -> Value {
    with_snapshot_from(
        input,
        agents,
        data,
        true,
        ThreadSenders {
            context: Some(crate::test_env::test_context()),
            ..Default::default()
        },
    )
}
fn with_snapshot_from(
    input: Value,
    agents: Vec<WebLiveAgent>,
    data: &DataAccess,
    can_read_pane_metadata: bool,
    mut senders: ThreadSenders,
) -> Value {
    let (tx, rx) = channels::unbounded();
    senders.to_screen = Some(SenderWithContext::new(tx));
    thread::scope(|scope| {
        scope.spawn(move || {
            let (ScreenInstruction::WebLiveAgents { reply }, _) =
                rx.recv_timeout(Duration::from_secs(5)).unwrap()
            else {
                panic!("expected snapshot")
            };
            reply.send(agents).unwrap();
        });
        handle(
            &input.to_string(),
            can_read_pane_metadata,
            ClientId::new(1),
            &senders,
            data,
        )
    })
}
#[test]
fn web_agents_validation_rejects_bad_operations_and_bounds_without_dispatch() {
    let (_dir, data) = data();
    let identity = json!({"id":"live","kind":"codex","session_id":"conversation"});
    let mut bad = vec![
        json!(null),
        json!([]),
        json!({}),
        json!({"op":"restart"}),
        json!({"op":"list","session":"arbitrary"}),
        json!({"op":"launch","submission_id":format!("{}.unknown",yinz_bus::agent_launch::server_instance()),"project":"project","kind":"unknown","checkout":{"type":"new","branch":"main"}}),
        json!({"op":"launch","submission_id":"test","project":"project","kind":"codex","checkout":{"type":"existing","path":"relative"}}),
        json!({"op":"launch","submission_id":"test","project":"project","kind":"codex","checkout":{"type":"new","branch":"topic","path":"/other"}}),
        json!({"op":"move","agent":identity,"destination":{"type":"tab","group":0,"tab":1}}),
        json!({"op":"move","agent":identity,"destination":{"type":"new_group","name":"bad\nname"}}),
        json!({"op":"close","agent":identity,"session":"peer"}),
        json!({"op":"event","run":"run","revision":0}),
        json!({"op":"event","run":"run","revision":i64::MAX as u64}),
        json!({"op":"event","run":"run","revision":u64::MAX}),
        json!({"op":"history","run":" ","from":0}),
        json!({"op":"history","run":"r","from":-1}),
        json!({"op":"history","run":"r","before":{"revision":1,"created_at_ms":i64::MAX}}),
        json!({"op":"history","run":"r","query":"x","before":{"revision":1,"created_at_ms":null}}),
        json!({"op":"history","run":"r","before":{"revision":1},"after_revision":2}),
        json!({"op":"tools","run":"r","revisions":[]}),
        json!({"op":"tools","run":"r","revisions":vec![1;31]}),
        json!({"op":"tools","run":"r","revisions":[1],"range":{}}),
        json!({"op":"tools","run":"r","range":{"start":{"revision":3},"end":{"revision":2}}}),
        json!({"op":"prompt","agent":identity,"text":"ok","submission_id":"x".repeat(65)}),
        json!({"op":"prompt","agent":identity,"text":"雪".repeat(11000),"submission_id":"retry"}),
        json!({"op":"prompt","agent":identity,"text":"bad\u{1b}text","submission_id":"retry"}),
        json!({"op":"prompt","agent":identity,"text":"  ","submission_id":"retry"}),
        json!({"op":"prompt","agent":identity,"text":"ok","submission_id":"has spaces"}),
        json!({"op":"keys","agent":identity,"keys":["Ctrl c"]}),
        json!({"op":"keys","agent":identity,"keys":[]}),
        json!({"op":"keys","agent":identity,"keys":vec!["enter";9]}),
        json!({"op":"terminal_input","agent":identity,"data":{"mouse":""}}),
        json!({"op":"terminal_input","agent":identity,"data":{"mouse":"x".repeat(32769)}}),
        json!({"op":"terminal_input","agent":identity,"data":{"mouse":123}}),
        json!({"op":"terminal_input","agent":identity,"data":{"mouse":"G1tNICEh","extra":true}}),
        json!({"op":"screen","agent":identity,"lines":0}),
        json!({"op":"screen","agent":identity,"lines":201}),
    ];
    for field in ["id", "kind", "session_id"] {
        let mut empty = identity.clone();
        empty[field] = json!("");
        bad.push(json!({"op":"focus","agent":empty}));
    }
    for request in bad {
        assert_eq!(
            handle(
                &request.to_string(),
                true,
                ClientId::new(1),
                &ThreadSenders {
                    context: Some(crate::test_env::test_context()),
                    ..Default::default()
                },
                &data
            )["error"]["code"],
            "invalid",
            "{request}"
        );
    }
    assert_eq!(
        Operation::parse(&" ".repeat(65537)).unwrap_err().code,
        "invalid"
    );
    for key in yinz_types::agent::control::WEB_KEYS {
        let op = Operation::parse(&json!({"op":"keys","agent":identity,"keys":[key]}).to_string())
            .unwrap();
        assert!(matches!(op, Operation::Keys { .. }));
        assert!(
            key.parse::<yinz_types::keys::KeyWithModifier>().is_ok(),
            "{key}"
        );
    }
}
#[test]
fn web_agents_list_keeps_pane_order_across_reports() {
    let (_dir, data) = data();
    let first = live("local", AgentState::Busy, true);
    let mut second = first.clone();
    second.id = "live:local:8".into();
    second.pane.id = PaneId::Terminal(TerminalId::new(8));
    for stamp in [None, Some(300)] {
        second.pane.process.last_hook_at_ms = stamp;
        let response = with_snapshot(
            json!({"op":"list"}),
            vec![second.clone(), first.clone()],
            &data,
        );
        let rows = &response["ok"]["agents"];
        assert_eq!(rows[0]["id"], first.id);
        assert_eq!(rows[1]["id"], second.id);
        assert_eq!(rows[1]["last_hook_at_ms"], json!(stamp));
    }
}

#[test]
fn web_agents_list_uses_session_order_and_peer_usage_without_local_collection() {
    let (_dir, data) = data();
    let mut peer = live("peer", AgentState::Waiting, false);
    peer.tab_group_session = "renamed-peer".into();
    let peer_id = peer.peer_detail_id().unwrap();
    let mut ungrouped = live("busy", AgentState::Busy, true);
    ungrouped.tab_group = None;
    let agents = vec![live("local", AgentState::Idle, true), peer, ungrouped];
    let response = with_snapshot(json!({"op":"list"}), agents.clone(), &data);
    assert_eq!(
        response["ok"]["counts"],
        json!({"waiting":1,"busy":1,"idle":1})
    );
    for (index, session, owner, group) in [
        (0, "busy", "busy", Value::Null),
        (
            1,
            "local",
            "local",
            json!({"id":0,"name":"Group for local"}),
        ),
        (
            2,
            "peer",
            "renamed-peer",
            json!({"id":0,"name":"Group for peer"}),
        ),
    ] {
        let row = &response["ok"]["agents"][index];
        assert_eq!(row["session"], session);
        assert_eq!(row["tab_group_session"], owner);
        assert_eq!(row.get("tab_group"), Some(&group));
        let id = if session == "peer" {
            peer_id.clone()
        } else {
            format!("live:{session}:7")
        };
        assert_eq!(
            row["ref"],
            json!({"id":id,"kind":"codex","session_id":"conversation"})
        );
    }
    assert_eq!(response["ok"]["agents"][2]["can_prompt"], true);
    let response = with_snapshot(json!({"op":"usage","agent":peer_id}), agents, &data);
    assert_eq!(response["ok"]["usage"]["status"], "unavailable");
    assert_eq!(
        response["ok"]["usage"]["message"],
        "Quota unavailable for peer-session agents"
    );
    // The palette's quota labels accompany the raw usage for the web info panel.
    assert_eq!(
        response["ok"]["display"],
        json!({"weekly_label":"Weekly · stale","value":null,"stale":true,"remaining":null,
            "short":"","other":[],"compact":"Quota unavailable for peer-session agents","reset":""})
    );
}
#[test]
fn web_agents_list_isolates_peer_labels_for_aliased_rows() {
    use agent_proto::agents::{rows, RunEntry, RunEntryKind};
    use project_data::{
        location::Location,
        projects::{self, Repository},
    };
    let (directory, data) = history_navigation_data();
    let mut original = live("stored", AgentState::Waiting, false);
    let mut replacement = live("stored", AgentState::Waiting, false);
    original.tab_group_session = "renamed".into();
    replacement.tab_group_session = "stored".into();
    assert_eq!(original.label_source.id, replacement.label_source.id);
    replacement.pane.process.agent.as_mut().unwrap().wait_reason =
        Some(yinz_types::agent::AgentWaitReason::Question);
    for (revision, host, at) in [
        (7, "test-host", Some(900)),
        (8, "test-host", Some(500)),
        (9, "test-host", None),
        (10, "different-host", Some(1000)),
        (11, "", Some(1100)),
    ] {
        let prompt = RunEntry {
            revision,
            kind: RunEntryKind::Prompt,
            text: "automated prompt".into(),
            created_at_ms: at,
            worker_id: Some("worker".into()),
            conversation_turn_id: None,
            event_id: None,
            tool: None,
        };
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &[rows::entry_mutation("replacement", &host.into(), &prompt)],
            )
            .unwrap();
    }
    let checkout = directory.path().join("alpha");
    let checkout = checkout.to_str().unwrap();
    let serving = Arc::new(yinz_runtime::RuntimeContext::new(
        crate::test_env::test_paths(),
        "serving-host".into(),
    ));
    // Both a different installation and an unattributed entry overlap the peer's run.
    for (revision, host, text) in [
        (5, serving.host_id.clone(), "serving installation reply"),
        (6, Default::default(), "unattributed reply"),
    ] {
        let entry = RunEntry {
            revision,
            kind: RunEntryKind::Message,
            text: text.into(),
            created_at_ms: None,
            worker_id: None,
            conversation_turn_id: None,
            event_id: None,
            tool: None,
        };
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &[rows::entry_mutation("replacement", &host, &entry)],
            )
            .unwrap();
    }
    let mut locations = serde_json::Map::new();
    for (agent, project, branch, run, owner) in [
        (&mut original, "alpha", "release", "run", "stored"),
        (&mut replacement, "beta", "develop", "replacement", "stored"),
    ] {
        let path = directory.path().join(project);
        let path = path.to_str().unwrap();
        let host = (project == "beta").then(|| "builder".to_owned());
        let location = Location::new(host.clone(), checkout);
        let mut registered = projects::validate(project, path).unwrap();
        registered.remote = Some(format!("git@example.com:team/{project}.git"));
        locations.insert(
            location.key(),
            json!(Repository {
                root: checkout.into(),
                host: host.clone(),
                remote: registered.remote.clone(),
                branch: Some(branch.into()),
                worktree_status: Some(projects::WorktreeStatus::Primary),
                ..Default::default()
            }),
        );
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &[projects::to_mutation(&registered)],
            )
            .unwrap();
        agent.label_source.cwd = Some(checkout.into());
        agent.label_source.host = host;
        agent.label_source.run = Some(palette::AgentRunSource {
            id: run.into(),
            include_legacy: false,
            host_id: yinz_types::internal_ids::HostId::new("test-host"),
            session: owner.into(),
        });
        agent.run = Some(run.into());
    }
    crate::project_provider::publish(
        1,
        json!({
            "providers": yinz_types::project_provider::providers(),
            "locations": locations,
        }),
    )
    .unwrap();
    for owner in [Some("stored"), Some("different-owner"), None] {
        match owner {
            Some(session) => {
                replacement.label_source.run.as_mut().unwrap().session = session.into()
            },
            None => replacement.label_source.run = None,
        }
        for agents in [
            vec![original.clone(), replacement.clone()],
            vec![replacement.clone(), original.clone()],
        ] {
            let result = with_snapshot_from(
                json!({"op":"list"}),
                agents,
                &data,
                true,
                ThreadSenders {
                    context: Some(serving.clone()),
                    ..Default::default()
                },
            );
            let rows = result["ok"]["agents"].as_array().unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0]["tab_group_session"], "renamed");
            assert_eq!(rows[0]["project"], "alpha");
            assert_eq!(rows[0]["branch"], "release");
            // Revisions 181 through 220 belong to a worker, outside the card's Timeline.
            assert_eq!(rows[0]["last_reply"]["text"], "needle run 180");
            assert_eq!(rows[0]["last_reply"]["revision"], 180);
            assert_eq!(rows[1]["project"], "beta");
            assert_eq!(rows[1]["branch"], "develop");
            assert_eq!(rows[1]["waiting_for_answer"], true);
            assert!(rows[0]["last_prompt_at_ms"].is_null());
            assert_eq!(
                rows[1]["last_prompt_at_ms"],
                json!((owner == Some("stored")).then_some(900))
            );
            if owner == Some("stored") {
                assert_eq!(
                    rows[1]["last_reply"]["text"],
                    "unrelated replacement message"
                );
            } else {
                assert!(rows[1]["last_reply"].is_null());
            }
        }
    }
    assert!(crate::project_provider::clear(1));
}

#[test]
fn web_agents_actions_reject_missing_and_stale_refs_without_routing() {
    let (_dir, data) = data();
    for (id, kind, conversation) in [
        ("unknown:peer:7", "codex", "conversation"),
        ("live:local:7", "claude", "conversation"),
        ("live:local:7", "codex", "old"),
    ] {
        for op in ["focus", "screen", "keys", "prompt", "discard_submission"] {
            let mut request =
                json!({"op":op,"agent":{"id":id,"kind":kind,"session_id":conversation}});
            if op == "keys" {
                request["keys"] = json!(["enter"]);
            }
            if op == "prompt" {
                request["text"] = json!("continue");
            }
            if matches!(op, "prompt" | "discard_submission") {
                request["submission_id"] = json!("retry");
            }
            let response =
                with_snapshot(request, vec![live("local", AgentState::Idle, true)], &data);
            assert_eq!(response["error"]["code"], "target_changed");
        }
    }
}
#[test]
fn web_agents_controls_keep_complete_guard_and_uncertain_submission_and_sanitize_reads() {
    let (_dir, data) = data();
    for op in [
        "prompt",
        "submission_status",
        "discard_submission",
        "screen",
        "keys",
        "focus",
    ] {
        let agent = live("local", AgentState::Idle, true);
        let mut request =
            json!({"op":op,"agent":{"id":agent.id,"kind":"codex","session_id":"conversation"}});
        if op == "prompt" {
            request["text"] = json!("continue");
        }
        if matches!(op, "prompt" | "submission_status" | "discard_submission") {
            request["submission_id"] = json!("retry");
        }
        if op == "keys" {
            request["keys"] = json!(["enter"]);
        }
        let (tx, rx) = channels::unbounded();
        let senders = ThreadSenders {
            context: Some(crate::test_env::test_context()),
            to_screen: Some(SenderWithContext::new(tx)),
            ..Default::default()
        };
        thread::scope(|scope| {
            scope.spawn(move || {
                let (ScreenInstruction::WebLiveAgents { reply }, _) = rx.recv().unwrap() else {
                    panic!("snapshot")
                };
                reply.send(vec![agent]).unwrap();
                let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
                if let ScreenInstruction::WebFocusAgent { reply, .. } = instruction {
                    reply.send(Err(WebFocusError::NoTerminal)).unwrap();
                    return;
                }
                let ScreenInstruction::AgentControlReply(
                    AgentRequest::WebGuarded {
                        expected_kind,
                        expected_session_id,
                        action,
                        ..
                    },
                    reply,
                ) = instruction
                else {
                    panic!("full guard")
                };
                assert_eq!(expected_kind, "codex");
                assert_eq!(expected_session_id, "conversation");
                if op == "discard_submission" {
                    assert!(matches!(
                        &action,
                        WebAgentAction::DiscardUnconfirmed { submission_id } if submission_id == "retry"
                    ));
                }
                if action.submission_id().is_some() {
                    drop(reply);
                } else {
                    let mut response = AgentResponse::new(AgentOutcome::Ok);
                    response.output = Some("hello\u{1b}\u{7f}\u{80}\n\tworld".into());
                    reply.send(response).unwrap();
                }
            });
            let response = handle(
                &request.to_string(),
                true,
                ClientId::new(1),
                &senders,
                &data,
            );
            match op {
                "prompt" | "discard_submission" => {
                    assert_eq!(response["ok"]["response"]["outcome"], "timed_out");
                    assert_eq!(response["ok"]["response"]["submission_id"], "retry");
                },
                "submission_status" => assert_eq!(response["error"]["code"], "unavailable"),
                "focus" => {
                    assert_eq!(response["error"]["code"], "unavailable");
                    assert_eq!(response["error"]["message"], "No terminal attached");
                },
                _ => assert_eq!(response["ok"]["response"]["output"], "hello\n\tworld"),
            }
        });
    }
}
#[test]
fn web_agents_tool_preview_writer_rejects_overflow_without_growing() {
    use std::io::Write;

    let mut writer = ToolPreviewWriter::default();
    writer
        .write_all(&vec![b' '; MAX_TOOL_PREVIEW_BYTES - 1])
        .unwrap();
    let capacity = writer.0.capacity();
    let error = writer.write_all(b"ab").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    assert_eq!(writer.0.len(), MAX_TOOL_PREVIEW_BYTES - 1);
    assert_eq!(writer.0.capacity(), capacity);

    writer.write_all(b"a").unwrap();
    assert_eq!(writer.0.len(), MAX_TOOL_PREVIEW_BYTES);
    assert_eq!(writer.0.last(), Some(&b'a'));
}

#[test]
fn web_agents_history_distinguishes_closed_questions_and_live_permissions_from_unavailable_lookups()
{
    use nix::poll::{poll, PollFd, PollFlags};
    use std::os::{fd::AsFd, unix::net::UnixListener};
    use yinz_process::{pty_host::protocol, questions::Submission};

    #[derive(serde::Deserialize)]
    enum LegacyMessage {
        Question(LegacyQuestionRequest),
    }

    #[derive(serde::Deserialize)]
    enum LegacyQuestionRequest {
        Query {
            kind: String,
            conversation: String,
            submission: Option<Submission>,
        },
    }

    let (_dir, data) = history_navigation_data();
    let context = crate::test_env::test_context();
    let sockets = context.paths.socket_dir();
    std::fs::create_dir_all(protocol::socket_dir(sockets)).unwrap();
    let owner = "0123456789ab";
    let listener = UnixListener::bind(protocol::socket_path(sockets, &owner.into())).unwrap();
    let input = json!({
        "command": "printf fixture > fixture.txt",
        "nested": (0..80).fold(json!("leaf"), |value, _| Value::Array(vec![value])),
    });
    let oversized_permission = json!({
        "kind": "tool",
        "name": "Bash",
        "input": {
            "command": "printf fixture",
            "nested": (0..100).fold(json!(vec![0; 24_000]), |value, _| Value::Array(vec![value])),
        },
    });
    assert!(oversized_permission.to_string().len() < 64 * 1024 - 256);
    assert!(
        serde_json::to_string_pretty(&oversized_permission["input"])
            .unwrap()
            .len()
            > MAX_RESPONSE_BODY
    );
    // Only the supervisor's successful null reply confirms closure.
    for (reference, supervisor_reply) in [
        (None, None),
        (Some("aaaaaaaaaaaa"), None),
        (Some(owner), Some(Value::Null)),
        (
            Some(owner),
            Some(json!({"token":"first","questions":[{
                "id":"color","header":"Color","question":"Which color?",
                "options":[{"label":"Blue","description":""}],
                "multiple":false,"custom":false,"secret":false
            }]})),
        ),
        (
            Some(owner),
            Some(json!({"token":"second","permission":{
                "kind":"tool","name":"Bash","input":input
            }})),
        ),
        (
            Some(owner),
            Some(json!({"token":"third","permission":{
                "kind":"plan","plan":"# Fixture plan"
            }})),
        ),
        (
            Some(owner),
            Some(json!({"token":"oversized","permission":oversized_permission})),
        ),
    ] {
        let permission = supervisor_reply
            .as_ref()
            .is_some_and(|group| group["permission"].is_object());
        // Any agent's tool request is shown. Only Claude has plans.
        let plan = supervisor_reply
            .as_ref()
            .is_some_and(|group| group["permission"]["kind"] == "plan");
        let kind = if plan { "claude" } else { "my-agent" };
        let mut agent = live("local", AgentState::Waiting, true);
        agent.pane.process.agent.as_mut().unwrap().kind = kind.into();
        let request = json!({"op":"history","agent":agent.id,"run":"run"});
        let (tx, rx) = channels::unbounded();
        let senders = ThreadSenders {
            context: Some(context.clone()),
            to_screen: Some(SenderWithContext::new(tx)),
            ..Default::default()
        };
        thread::scope(|scope| {
            scope.spawn(|| loop {
                match rx.recv_timeout(Duration::from_secs(5)).unwrap().0 {
                    ScreenInstruction::WebLiveAgents { reply } => {
                        reply.send(vec![agent.clone()]).unwrap()
                    },
                    ScreenInstruction::AgentControlReply(
                        AgentRequest::WebGuarded {
                            action: WebAgentAction::QuestionOwner { run },
                            expected_kind,
                            expected_session_id,
                            ..
                        },
                        reply,
                    ) => {
                        assert_eq!(
                            (
                                run.as_str(),
                                expected_kind.as_str(),
                                expected_session_id.as_str()
                            ),
                            ("run", kind, "conversation")
                        );
                        let mut response = AgentResponse::new(AgentOutcome::Ok);
                        response.output = reference.map(str::to_owned);
                        reply.send(response).unwrap();
                        break;
                    },
                    _ => panic!("unexpected question lookup"),
                }
            });
            if let Some(value) = &supervisor_reply {
                scope.spawn(|| {
                    let mut fds = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
                    assert_eq!(poll(&mut fds, 5000u16).unwrap(), 1);
                    let (mut stream, _) = listener.accept().unwrap();
                    let query = protocol::read_msg::<Value, _>(&mut stream)
                        .unwrap()
                        .unwrap();
                    assert_eq!(query["Question"]["Query"]["include_permissions"], true);
                    let LegacyMessage::Question(LegacyQuestionRequest::Query {
                        kind: provider,
                        conversation,
                        submission,
                    }) = serde_json::from_value(query).unwrap();
                    assert_eq!(provider, kind);
                    assert_eq!(conversation, "conversation");
                    assert!(submission.is_none());
                    protocol::write_msg(&mut stream, value).unwrap();
                });
            }
            let response = handle(
                &request.to_string(),
                true,
                ClientId::new(1),
                &senders,
                &data,
            );
            let envelope = json!({"id":"history","reply":response}).to_string();
            assert!(envelope.len() <= MAX_RESPONSE_BODY);
            let decoded: Value = serde_json::from_str(&envelope).unwrap();
            assert_eq!(decoded["reply"], response);
            let page = &decoded["reply"]["ok"];
            assert!(!page["events"].as_array().unwrap().is_empty());
            let pending = page["live"].get(if permission {
                "pending_permission"
            } else {
                "pending_question"
            });
            if let Some(group) = supervisor_reply
                .as_ref()
                .filter(|group| group["permission"]["kind"] == "tool")
            {
                let pending = pending.unwrap();
                assert_eq!(pending["token"], group["token"]);
                let preview = &pending["permission"];
                assert_eq!(preview["kind"], "tool");
                assert_eq!(preview["name"], "Bash");
                assert!(preview.get("input").is_none());
                let preview = preview["input_preview"].as_str().unwrap();
                let original = &group["permission"]["input"];
                if group["token"] == "oversized" {
                    assert_eq!(preview, original.to_string());
                } else {
                    assert!(preview.starts_with("{\n  \"command\": "));
                }
                assert_eq!(&serde_json::from_str::<Value>(preview).unwrap(), original);
            } else {
                assert_eq!(pending, supervisor_reply.as_ref());
            }
            assert_eq!(
                page["live"]["question_unavailable"] == true,
                supervisor_reply.is_none()
            );
        });
    }
}

#[test]
fn web_agents_permission_reply_requires_the_current_run() {
    let (_dir, data) = history_navigation_data();
    let mut agent = live("local", AgentState::Waiting, true);
    agent.pane.process.agent.as_mut().unwrap().kind = "claude".into();
    let request = json!({
        "op":"answer_question","agent":{"id":agent.id,"kind":"claude","session_id":"conversation"},
        "run":"old-run","submission":{"token":"old-token","decision":"allow"}
    });
    let (tx, rx) = channels::unbounded();
    let senders = ThreadSenders {
        to_screen: Some(SenderWithContext::new(tx)),
        ..Default::default()
    };
    thread::scope(|scope| {
        scope.spawn(|| {
            let ScreenInstruction::WebLiveAgents { reply } =
                rx.recv_timeout(Duration::from_secs(5)).unwrap().0
            else {
                panic!("expected live agents lookup");
            };
            reply.send(vec![agent]).unwrap();
            let ScreenInstruction::AgentControlReply(
                AgentRequest::WebGuarded {
                    action: WebAgentAction::QuestionOwner { run },
                    ..
                },
                reply,
            ) = rx.recv_timeout(Duration::from_secs(5)).unwrap().0
            else {
                panic!("expected guarded prompt lookup");
            };
            assert_eq!(run, "old-run");
            reply
                .send(AgentResponse::new(AgentOutcome::TargetChanged))
                .unwrap();
        });
        let response = handle(
            &request.to_string(),
            true,
            ClientId::new(1),
            &senders,
            &data,
        );
        assert_eq!(response["error"]["code"], "target_changed", "{response}");
    });
}

#[test]
fn web_agents_history_preserves_navigation_and_empty_activity_replacements() {
    let c = |revision| Cursor {
        created_at_ms: None,
        revision,
    };
    let scope = Range {
        start: Some(c(1)),
        end: Some(c(9)),
        worker: Some("worker".into()),
    };
    let reply = HistoryReply::Run {
        header: Default::default(),
        events: vec![palette::HistoryEvent {
            range: Some(scope.clone()),
            tool_calls: 2,
            revision: 3,
            kind: "tools".into(),
            time: "time".into(),
            created_at_ms: None,
            markdown: "".into(),
            truncated: false,
        }],
        suppressed_result_revisions: vec![],
        activity_ranges: vec![
            scope.clone(),
            Range {
                start: Some(c(9)),
                end: None,
                worker: Some("worker".into()),
            },
        ],
        rows: vec![
            palette::HistoryRow {
                id: "earlier".into(),
                label: "".into(),
                description: "".into(),
                action: HistoryAction::Conversation {
                    id: "run".into(),
                    worker: Some("worker".into()),
                    before: Some(c(2)),
                    after_revision: None,
                },
            },
            palette::HistoryRow {
                id: "received".into(),
                label: "".into(),
                description: "".into(),
                action: HistoryAction::Conversation {
                    id: "run".into(),
                    worker: Some("worker".into()),
                    before: None,
                    after_revision: Some(10),
                },
            },
            palette::HistoryRow {
                id: "resume".into(),
                label: "".into(),
                description: "".into(),
                action: HistoryAction::Resume { id: "run".into() },
            },
        ],
        status: "partial".into(),
    };
    let page = adapt(reply, "run", None, None, false, Some("missing"), false).unwrap();
    assert_eq!(page["activity_ranges"].as_array().unwrap().len(), 2);
    assert_eq!(
        page["events"][0]["range"],
        serde_json::to_value(scope).unwrap()
    );
    assert_eq!(page["events"][0]["revisions"], json!([]));
    assert_eq!(page["navigation"]["received"]["after_revision"], 10);
    assert_eq!(
        page["navigation"]["earlier"]["before"]["created_at_ms"],
        Value::Null
    );
    assert!(page["navigation"].get("resume").is_none());
    assert_eq!(page["resumable"], false);
    for request in page["navigation"].as_object().unwrap().values() {
        Operation::parse(&request.to_string()).unwrap();
    }
    Operation::parse(&page["events"][0]["request"].to_string()).unwrap();
}
#[test]
fn web_agents_stored_history_without_live_snapshot_and_missing_event_error() {
    let (_dir, data) = data();
    let reply = handle(
        r#"{"op":"history","run":"old"}"#,
        true,
        ClientId::new(1),
        &ThreadSenders {
            context: Some(crate::test_env::test_context()),
            ..Default::default()
        },
        &data,
    );
    assert_eq!(reply["ok"]["run"], "old");
    let reply = handle(
        r#"{"op":"event","run":"old","revision":1}"#,
        true,
        ClientId::new(1),
        &ThreadSenders {
            context: Some(crate::test_env::test_context()),
            ..Default::default()
        },
        &data,
    );
    assert_eq!(reply["error"]["code"], "not_found");
    let reply = with_snapshot(
        json!({"op":"history","agent":"missing","run":"old"}),
        vec![],
        &data,
    );
    assert_eq!(reply["ok"]["agent_gone"], true);
    let reply = with_snapshot(
        json!({"op":"history","agent":"live:local:7","run":"old","before":{"revision":99},"worker":"old-worker"}),
        vec![live("local", AgentState::Idle, true)],
        &data,
    );
    assert_eq!(reply["ok"]["run"], "run");
    assert_eq!(reply["ok"]["retargeted"], true);
    assert_eq!(reply["ok"]["header"]["name"], "live task");
}

fn history_navigation_data() -> (tempfile::TempDir, DataAccess) {
    use agent_proto::agents::{rows, AgentRun, RunEntry, RunEntryKind, RunOutcome};
    use yinz_types::plugin_data::REV_ABSENT;
    let (directory, data) = data();
    for (id, revisions) in [
        ("run", 101..=220),
        ("replacement", 1..=4),
        ("previous", 1..=1),
        ("original", 1..=1),
    ] {
        let run = AgentRun {
            id: id.into(),
            pane_id: 7,
            yinz_session_name: "stored".into(),
            host_id: yinz_types::internal_ids::HostId::new("test-host"),
            origin_run_id: (id == "run").then(|| "original".into()),
            previous_run_id: (id == "run").then(|| "previous".into()),
            start_cwd: None,
            session_id: "conversation".into(),
            kind: "codex".into(),
            cwd: None,
            host: None,
            settings: yinz_types::agent::AgentSettings::new(Some("gpt-5"), Some("low")),
            bubblewrap: None,
            started_at_ms: 100,
            ended_at_ms: None,
            outcome: RunOutcome::Active,
            revision: *revisions.end(),
            summarized_revision: 0,
            summary: None,
            entries: revisions
                .map(|revision| RunEntry {
                    worker_id: (id == "run" && revision > 180).then(|| "old-worker".into()),
                    conversation_turn_id: (id == "run" && revision >= 180).then(|| "turn".into()),
                    revision,
                    event_id: None,
                    kind: RunEntryKind::Message,
                    text: if id == "replacement" && revision == 4 {
                        "unrelated replacement message".into()
                    } else {
                        format!("needle {id} {revision}")
                    },
                    // An old chronological cursor excludes the replacement's later messages;
                    // an old delivery/search watermark excludes its lower revisions.
                    created_at_ms: Some(if id == "replacement" {
                        2_000_000 + revision as i64
                    } else {
                        revision as i64 * 1000
                    }),
                    tool: None,
                })
                .collect(),
        };
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &rows::run_mutations(&run, REV_ABSENT),
            )
            .unwrap();
    }
    (directory, data)
}

fn history_navigation_page(
    mut request: Value,
    agents: Option<Vec<WebLiveAgent>>,
    data: &DataAccess,
) -> Value {
    // Follow the emitted request as documented, without restoring its agent binding.
    request["tz"] = json!("UTC");
    Operation::parse(&request.to_string()).unwrap();
    let reply = match agents {
        Some(agents) => with_snapshot(request.clone(), agents, data),
        None => handle(
            &request.to_string(),
            true,
            ClientId::new(1),
            &ThreadSenders {
                context: Some(crate::test_env::test_context()),
                ..Default::default()
            },
            data,
        ),
    };
    assert!(reply.get("ok").is_some(), "{request}: {reply}");
    let page = reply["ok"].clone();
    for request in page["navigation"].as_object().unwrap().values() {
        Operation::parse(&request.to_string()).unwrap();
    }
    for event in page["events"].as_array().unwrap() {
        Operation::parse(&event["request"].to_string()).unwrap();
        assert!(event["request"].get("agent").is_none());
    }
    page
}

#[test]
fn agent_settings_are_available_in_archived_web_details() {
    let (_dir, data) = history_navigation_data();
    let page = history_navigation_page(json!({"op":"history","run":"run"}), None, &data);
    let header = &page["header"];
    assert_eq!(header["model"], "gpt-5");
    assert_eq!(header["effort"], "low");
    assert!(header["details"]
        .as_str()
        .unwrap()
        .contains("Model: gpt-5\nEffort: low"));
}

#[test]
fn main_only_archive_reads_exclude_worker_messages() {
    let (_dir, data) = history_navigation_data();
    let source = palette::AgentRunSource {
        id: "run".into(),
        include_legacy: true,
        host_id: yinz_types::internal_ids::HostId::new("test-host"),
        session: "stored".into(),
    };
    for (filter, revision) in [
        (json!({"main_only":true}), json!(180)),
        (json!({"main_only":true,"turn":"turn"}), json!(180)),
        (
            json!({"main_only":true,"turn":"turn","after":180}),
            Value::Null,
        ),
        (json!({"main_only":true,"after":180}), Value::Null),
        (json!({"main_only":true,"after":179}), json!(180)),
        (
            json!({"main_only":true,"query":"needle run 220"}),
            Value::Null,
        ),
        (json!({"main_only":true,"revision":220}), Value::Null),
    ] {
        let reply =
            history::assistant_reply(&data, &source, &serde_json::from_value(filter).unwrap())
                .unwrap();
        assert_eq!(json!(reply)["revision"], revision);
    }
}

#[test]
fn web_agents_refresh_reports_legacy_completion_repaired_since_last_visit() {
    use agent_proto::agents::{rows, RunEntry, RunEntryKind};
    let (_dir, data) = history_navigation_data();
    let request = json!({"op":"history","run":"replacement"});
    let mut entry = RunEntry {
        revision: 5,
        created_at_ms: Some(2_000_005),
        kind: RunEntryKind::Result,
        text: "repaired answer".into(),
        worker_id: None,
        conversation_turn_id: None,
        event_id: None,
        tool: None,
    };
    let save = |e: &RunEntry| {
        data.plugin_data()
            .apply(
                project_data::store::SHARED,
                &[rows::entry_mutation(
                    "replacement",
                    &yinz_types::internal_ids::HostId::new("test-host"),
                    e,
                )],
            )
            .unwrap();
    };
    save(&entry);
    let first = history_navigation_page(request.clone(), None, &data);
    assert_eq!(
        first["events"].as_array().unwrap().last().unwrap()["kind"],
        "result"
    );
    entry.revision = 6;
    entry.kind = RunEntryKind::Message;
    save(&entry);
    let catch_up = history_navigation_page(first["navigation"]["received"].clone(), None, &data);
    let fresh = history_navigation_page(request, None, &data);
    let source = palette::AgentRunSource {
        id: "replacement".into(),
        host_id: yinz_types::internal_ids::HostId::new("test-host"),
        session: "stored".into(),
        include_legacy: false,
    };
    let agent = WebAgentRef {
        id: "local".into(),
        kind: "codex".into(),
        session_id: "conversation".into(),
    };
    assert!(history::action_event(&data, &source, &agent, 5)
        .unwrap()
        .is_none());
    assert_eq!(fresh["suppressed_result_revisions"], json!([5]));
    assert_eq!(catch_up["suppressed_result_revisions"], json!([5]));
    assert!(fresh["events"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["revision"] != 5));
}

#[test]
fn web_agents_peer_detail_selector_keeps_aliased_rows_and_history_separate() {
    let (_directory, data) = history_navigation_data();
    let mut renamed = live("old-name", AgentState::Waiting, false);
    renamed.tab_group_session = "new-name".into();
    let mut replacement = live("old-name", AgentState::Waiting, false);
    replacement.pane.process.agent.as_mut().unwrap().session_id = Some("other-conversation".into());
    replacement.run = Some("replacement".into());
    assert_eq!(renamed.id, replacement.id);
    let original_id = renamed.peer_detail_id().unwrap();
    let other_id = replacement.peer_detail_id().unwrap();
    assert_ne!(original_id, other_id);
    assert!(!original_id.contains("conversation"));
    let forward = vec![renamed.clone(), replacement.clone()];
    let reverse = vec![replacement.clone(), renamed.clone()];
    for agents in [&forward, &reverse] {
        let list = with_snapshot(json!({"op":"list"}), agents.clone(), &data);
        for (id, name) in [(&original_id, "new-name"), (&other_id, "old-name")] {
            let rows = list["ok"]["agents"].as_array().unwrap();
            assert_eq!(rows.iter().filter(|row| row["detail_id"] == *id).count(), 1);
            assert!(rows
                .iter()
                .any(|row| row["detail_id"] == *id && row["tab_group_session"] == name));
        }
        for (id, run, conversation) in [
            (&original_id, "run", "conversation"),
            (&other_id, "replacement", "other-conversation"),
        ] {
            let page = history_navigation_page(
                json!({"op":"history","agent":id,"run":run}),
                Some(agents.clone()),
                &data,
            );
            assert_eq!(page["run"], run);
            assert_eq!(page["retargeted"], false);
            assert_eq!(page["live"]["ref"]["session_id"], conversation);
            assert_eq!(page["live"]["detail_id"], *id);
            assert_eq!(page["live"]["ref"]["id"], *id);
            assert_eq!(page["navigation"]["received"]["agent"], *id);
            assert!(page["navigation"]
                .get("previous")
                .is_none_or(|r| r.get("agent").is_none()));
            assert!(page["navigation"]
                .get("origin")
                .is_none_or(|r| r.get("agent").is_none()));
        }
    }
    for (id, agents) in [
        (renamed.id.clone(), reverse.clone()),
        (
            original_id.clone(),
            vec![renamed.clone(), renamed.clone(), replacement.clone()],
        ),
        (original_id.clone(), vec![replacement.clone()]),
    ] {
        let page = history_navigation_page(
            json!({"op":"history","agent":id,"run":"run"}),
            Some(agents.clone()),
            &data,
        );
        assert_eq!(page["run"], "run");
        assert_eq!(page["agent_gone"], true);
        assert!(page["live"].is_null());
        assert!(page["events"].to_string().contains("needle run"));
        assert_eq!(
            with_snapshot(json!({"op":"usage","agent":id}), agents, &data)["error"]["code"],
            "not_found"
        );
    }
    let usage = with_snapshot(json!({"op":"usage","agent":original_id}), reverse, &data);
    assert_eq!(
        usage["ok"]["usage"]["message"],
        "Quota unavailable for peer-session agents"
    );
    let mut ambiguous_ref = renamed.clone();
    ambiguous_ref.tab_group_session = "duplicate-cache-owner".into();
    let ambiguous_agents = vec![renamed.clone(), ambiguous_ref];
    let list = with_snapshot(json!({"op":"list"}), ambiguous_agents.clone(), &data);
    let rows = list["ok"]["agents"].as_array().unwrap();
    assert!(rows.iter().all(|row| row.get("detail_id").is_none()));
    assert!(rows
        .iter()
        .all(|row| row["ref"]["session_id"] == "" && row["can_prompt"] == false));
    let ambiguous = history_navigation_page(
        json!({"op":"history","agent":original_id,"run":"run"}),
        Some(ambiguous_agents),
        &data,
    );
    assert_eq!(ambiguous["agent_gone"], true);
    assert!(ambiguous["live"].is_null());

    renamed.run = None;
    assert_eq!(
        renamed.peer_detail_id().as_deref(),
        Some(original_id.as_str())
    );
    let before = history_navigation_page(
        json!({"op":"history","agent":original_id,"run":"run"}),
        Some(vec![renamed.clone()]),
        &data,
    );
    renamed.session = renamed.tab_group_session.clone();
    renamed.id = "live:new-name:7".into();
    renamed.run = Some("replacement".into());
    assert_eq!(
        renamed.peer_detail_id().as_deref(),
        Some(original_id.as_str())
    );
    let after = history_navigation_page(
        before["navigation"]["received"].clone(),
        Some(vec![replacement.clone(), renamed.clone()]),
        &data,
    );
    assert_eq!(after["run"], "replacement");
    assert_eq!(after["retargeted"], true);
    assert_eq!(after["live"]["ref"]["id"], original_id);
    assert_eq!(after["live"]["ref"]["session_id"], "conversation");
    assert!(after["events"].to_string().contains("needle replacement 1"));
    renamed.pane.process.agent.as_mut().unwrap().session_id = None;
    let runless_id = renamed.peer_detail_id().unwrap();
    assert_ne!(runless_id, original_id);
    let page = history_navigation_page(
        after["navigation"]["received"].clone(),
        Some(vec![renamed]),
        &data,
    );
    assert_eq!(page["agent_gone"], true);
    assert!(page["live"].is_null());
}

#[test]
fn web_agents_history_navigation_refresh_tracks_live_gone_and_returned_agents() {
    let (_directory, data) = history_navigation_data();
    let agent = live("local", AgentState::Idle, true);
    let page = history_navigation_page(
        json!({"op":"history","agent":agent.id,"run":"run"}),
        Some(vec![agent.clone()]),
        &data,
    );
    let refresh = page["navigation"]["received"].clone();
    assert_eq!(refresh["agent"], agent.id);
    assert!(refresh["after_revision"].as_u64().unwrap() > 100);
    let mut updated = agent.clone();
    updated.header.name = "updated live header".into();
    let unchanged = history_navigation_page(refresh, Some(vec![updated]), &data);
    assert_eq!(unchanged["retargeted"], false);
    assert_eq!(unchanged["agent_gone"], false);
    assert_eq!(unchanged["header"]["name"], "updated live header");
    assert_eq!(unchanged["live"]["id"], agent.id);
    assert!(unchanged["live"].get("tab_group").is_none());
    assert!(unchanged["live"].get("tab_group_session").is_none());
    assert_eq!(
        unchanged["navigation"]["received"],
        page["navigation"]["received"]
    );

    // Latest retains actual stored content when the agent disappears; its returned
    // refresh must keep checking for the same agent on every subsequent call.
    let gone = history_navigation_page(page["navigation"]["latest"].clone(), Some(vec![]), &data);
    assert_eq!(gone["run"], "run");
    assert_eq!(gone["retargeted"], false);
    assert_eq!(gone["agent_gone"], true);
    assert!(gone["live"].is_null());
    assert!(gone["events"].to_string().contains("needle run"));
    let gone_again =
        history_navigation_page(gone["navigation"]["received"].clone(), Some(vec![]), &data);
    assert_eq!(gone_again["agent_gone"], true);
    assert!(gone_again["live"].is_null());
    assert_eq!(gone_again["navigation"]["received"]["agent"], agent.id);

    let mut returned = agent.clone();
    returned.run = Some("replacement".into());
    returned.header.name = "returned agent".into();
    let replacement = history_navigation_page(
        gone_again["navigation"]["received"].clone(),
        Some(vec![returned]),
        &data,
    );
    assert_eq!(replacement["run"], "replacement");
    assert_eq!(replacement["retargeted"], true);
    assert_eq!(replacement["agent_gone"], false);
    assert_eq!(replacement["header"]["name"], "returned agent");
    assert_eq!(replacement["live"]["id"], agent.id);
    assert_eq!(replacement["events"].as_array().unwrap().len(), 4);
    assert!(replacement["events"]
        .to_string()
        .contains("needle replacement 1"));
    assert_eq!(replacement["navigation"]["received"]["run"], "replacement");
    assert_eq!(replacement["navigation"]["received"]["agent"], agent.id);
    assert_eq!(replacement["navigation"]["received"]["after_revision"], 5);
}

#[test]
fn web_agents_history_navigation_continuations_retarget_and_reset_cursors() {
    let (_directory, data) = history_navigation_data();
    let agent = live("local", AgentState::Idle, true);
    let page = history_navigation_page(
        json!({"op":"history","agent":agent.id,"run":"run","worker":"old-worker"}),
        Some(vec![agent.clone()]),
        &data,
    );
    let earlier = page["navigation"]["earlier"].clone();
    assert_eq!(earlier["agent"], agent.id);
    assert_eq!(earlier["worker"], "old-worker");
    assert!(earlier["before"]["revision"].as_u64().unwrap() > 180);
    let older = history_navigation_page(earlier.clone(), Some(vec![agent.clone()]), &data);
    assert_eq!(older["retargeted"], false);
    assert_eq!(older["live"]["id"], agent.id);
    let revisions: Vec<_> = older["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["revision"].as_u64().unwrap())
        .collect();
    assert!(!revisions.is_empty());
    assert!(revisions
        .iter()
        .all(|rev| *rev > 180 && *rev < earlier["before"]["revision"].as_u64().unwrap()));
    assert_eq!(older["navigation"]["latest"]["worker"], "old-worker");

    let search = history_navigation_page(
        json!({"op":"history","agent":agent.id,"run":"run","query":"needle"}),
        Some(vec![agent.clone()]),
        &data,
    );
    let continuation = search["navigation"]["continue"].clone();
    assert_eq!(continuation["agent"], agent.id);
    assert_eq!(continuation["query"], "needle");
    assert!(continuation["from"].as_u64().unwrap() > 100);
    let next = history_navigation_page(continuation.clone(), Some(vec![agent.clone()]), &data);
    assert_eq!(next["retargeted"], false);
    assert!(
        next["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["revision"].as_u64().unwrap()
                >= continuation["from"].as_u64().unwrap())
    );

    let mut replaced = agent.clone();
    replaced.run = Some("replacement".into());
    for request in [
        earlier,
        page["navigation"]["received"].clone(),
        page["navigation"]["latest"].clone(),
        continuation,
    ] {
        let searching = request["query"] == "needle";
        let replacement = history_navigation_page(request, Some(vec![replaced.clone()]), &data);
        assert_eq!(replacement["retargeted"], true);
        assert_eq!(replacement["run"], "replacement");
        assert_eq!(
            replacement["events"].as_array().unwrap().len(),
            if searching { 3 } else { 4 }
        );
        assert!(replacement["events"]
            .to_string()
            .contains("needle replacement 1"));
        assert!(!replacement["events"].to_string().contains("needle run"));
        for request in replacement["navigation"].as_object().unwrap().values() {
            assert_eq!(request["run"], "replacement");
            if request["op"] == "history" {
                assert_eq!(request["agent"], agent.id);
            } else {
                // Retained event/hit/tools readers stay independent of the live pane.
                assert!(request.get("agent").is_none());
            }
            assert!(request["worker"].is_null());
            assert!(request["before"].is_null());
        }
    }

    // Intentional lineage browsing stays snapshot-free even if the live agent
    // has moved elsewhere. Run-only history also emits no live binding.
    for (link, run) in [("previous", "previous"), ("origin", "original")] {
        let request = page["navigation"][link].clone();
        assert!(request.get("agent").is_none());
        let stored = history_navigation_page(request, None, &data);
        assert_eq!(stored["run"], run);
        assert_eq!(stored["retargeted"], false);
        assert_eq!(stored["agent_gone"], false);
        assert!(stored["live"].is_null());
        assert!(stored["events"]
            .to_string()
            .contains(&format!("needle {run} 1")));
        for request in stored["navigation"].as_object().unwrap().values() {
            assert!(request.get("agent").is_none());
        }
    }
}

#[test]
fn web_agents_history_navigation_excludes_self_lineage_and_other_run_links() {
    let reply = HistoryReply::Run {
        header: Default::default(),
        events: vec![],
        suppressed_result_revisions: vec![],
        activity_ranges: vec![],
        rows: ["previous", "origin", "latest", "other"]
            .into_iter()
            .map(|id| palette::HistoryRow {
                id: id.into(),
                label: String::new(),
                description: String::new(),
                action: HistoryAction::Run {
                    id: if id == "other" { "other-run" } else { "run" }.into(),
                    from: None,
                    query: String::new(),
                },
            })
            .collect(),
        status: String::new(),
    };
    let page = adapt(reply, "run", None, None, false, Some("missing"), false).unwrap();
    assert_eq!(page["navigation"]["latest"]["agent"], "missing");
    for id in ["previous", "origin", "other"] {
        assert!(page["navigation"][id].get("agent").is_none());
    }
    for request in page["navigation"].as_object().unwrap().values() {
        Operation::parse(&request.to_string()).unwrap();
    }
}

#[test]
fn web_agents_peer_controls_keep_wire_guard_and_retry_id_on_disconnect() {
    use nix::poll::{poll, PollFd, PollFlags};
    use std::os::{fd::AsFd, unix::net::UnixListener};
    use yinz_ipc::ipc::{ClientToServerMsg, IpcRecv, IpcSenderWithContext, ServerToClientMsg};
    let (_dir, data) = data();
    let dir = tempfile::tempdir().unwrap();
    let session = format!("web-{}", dir.path().file_name().unwrap().to_str().unwrap());
    let renamed_session = format!("{session}-new");
    std::fs::create_dir_all(crate::test_env::test_paths().socket_dir()).unwrap();
    let socket = crate::test_env::test_paths()
        .socket_dir()
        .to_path_buf()
        .join(&session);
    let renamed_socket = crate::test_env::test_paths()
        .socket_dir()
        .to_path_buf()
        .join(&renamed_session);
    let listener = UnixListener::bind(&socket).unwrap();
    let renamed_listener = UnixListener::bind(&renamed_socket).unwrap();
    let mut original = live(&session, AgentState::Idle, false);
    original.tab_group_session = renamed_session.clone().into();
    let replacement = live(&session, AgentState::Idle, false);
    let legacy_id = original.id.clone();
    let mut published = original.clone();
    published.session = renamed_session.clone().into();
    published.id = format!("live:{renamed_session}:7");
    let reference = |id: &str| json!({"id":id,"kind":"codex","session_id":"conversation"});
    let original_id = original.peer_detail_id().unwrap();
    let replacement_id = replacement.peer_detail_id().unwrap();
    assert_eq!(original.id, replacement.id);
    assert_eq!(
        published.peer_detail_id().as_deref(),
        Some(original_id.as_str())
    );
    let agents = vec![replacement.clone(), published.clone()];
    for (op, target, snapshot, destination, other) in [
        (
            "screen",
            &original,
            vec![original.clone()],
            &renamed_listener,
            &listener,
        ),
        (
            "keys",
            &published,
            agents.clone(),
            &renamed_listener,
            &listener,
        ),
        (
            "prompt",
            &original,
            vec![original.clone()],
            &renamed_listener,
            &listener,
        ),
        (
            "prompt",
            &published,
            agents.clone(),
            &renamed_listener,
            &listener,
        ),
        (
            "keys",
            &replacement,
            agents.clone(),
            &listener,
            &renamed_listener,
        ),
    ] {
        let reference = reference(&target.peer_detail_id().unwrap());
        let mut request = json!({"op":op,"agent":reference});
        if op == "keys" {
            request["keys"] = json!(["y"]);
        }
        if op == "prompt" {
            request["text"] = json!("continue");
            request["submission_id"] = json!("peer-retry");
        }
        let (tx, rx) = channels::unbounded();
        let senders = ThreadSenders {
            context: Some(crate::test_env::test_context()),
            to_screen: Some(SenderWithContext::new(tx)),
            ..Default::default()
        };
        thread::scope(|scope| {
            scope.spawn(move || {
                let (ScreenInstruction::WebLiveAgents { reply }, _) =
                    rx.recv_timeout(Duration::from_secs(5)).unwrap()
                else {
                    panic!("snapshot")
                };
                reply.send(snapshot).unwrap();
            });
            scope.spawn(|| {
                let mut sockets = [
                    PollFd::new(destination.as_fd(), PollFlags::POLLIN),
                    PollFd::new(other.as_fd(), PollFlags::POLLIN),
                ];
                assert_eq!(poll(&mut sockets, 5000u16).unwrap(), 1);
                if sockets[1].revents().unwrap().contains(PollFlags::POLLIN) {
                    drop(other.accept().unwrap());
                    panic!("guarded request went to the wrong owner");
                }
                let (connection, _) = destination.accept().unwrap();
                let connection =
                    interprocess::os::unix::uds_local_socket::Stream::from(connection).into();
                let mut sender = IpcSenderWithContext::<ServerToClientMsg>::new(connection);
                let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
                receiver
                    .set_recv_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let IpcRecv::Msg(
                    ClientToServerMsg::AgentControl(AgentRequest::WebPeerGuarded {
                        expected_instance,
                        pane_id,
                        expected_kind,
                        expected_session_id,
                        action,
                    }),
                    _,
                ) = receiver.recv_client_msg()
                else {
                    panic!("guarded wire request")
                };
                assert_eq!(Some(&expected_instance), target.peer_instance.as_ref());
                assert_eq!(pane_id, original.pane.id);
                assert_eq!(expected_kind, "codex");
                assert_eq!(expected_session_id, "conversation");
                if op == "prompt" {
                    assert_eq!(action.submission_id(), Some("peer-retry"));
                    return;
                }
                let mut response = AgentResponse::new(AgentOutcome::TargetChanged);
                response.message = Some("replacement detected by owning screen".into());
                sender
                    .send_server_msg(ServerToClientMsg::AgentControl(response))
                    .unwrap();
                assert!(matches!(
                    receiver.recv_client_msg(),
                    IpcRecv::Msg(ClientToServerMsg::ClientExited, _)
                ));
            });
            let response = handle(
                &request.to_string(),
                true,
                ClientId::new(1),
                &senders,
                &data,
            );
            if op == "prompt" {
                assert_eq!(response["ok"]["response"]["submission_id"], "peer-retry");
                assert!(response["ok"]["response"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("unknown"));
            } else {
                assert_eq!(response["ok"]["response"]["outcome"], "target_changed");
            }
        });
    }
    let keys = |id| json!({"op":"keys","agent":reference(id),"keys":["y"]});
    for (id, snapshot) in [
        (legacy_id.as_str(), vec![replacement.clone()]),
        (original_id.as_str(), vec![replacement.clone()]),
        (
            replacement_id.as_str(),
            vec![replacement.clone(), replacement.clone()],
        ),
    ] {
        assert_eq!(
            with_snapshot(keys(id), snapshot, &data)["error"]["code"],
            "target_changed"
        );
    }
    let mut legacy = replacement.clone();
    legacy.peer_instance = None;
    let list = with_snapshot(json!({"op":"list"}), vec![legacy], &data);
    let row = &list["ok"]["agents"][0];
    assert!(row.get("detail_id").is_none());
    assert_eq!(row["can_prompt"], false);
    assert_eq!(row["run"], "run");
    drop(renamed_listener);
    std::fs::remove_file(renamed_socket).unwrap();
    let disconnected = with_snapshot(keys(&original_id), agents, &data);
    assert!(disconnected["ok"]["response"]["message"]
        .as_str()
        .unwrap()
        .contains("Cannot connect to agent session"));
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    drop(listener);
    std::fs::remove_file(socket).unwrap();
}

#[test]
fn web_agents_prompts_list_previews_and_load_one_whole_text() {
    use agent_proto::agents::{rows, RunEntry, RunEntryKind};
    let (_dir, data) = data();
    let long = |revision: u64| {
        let filler = "word ".repeat(2_000);
        format!("Review\nchange {revision}. {filler}needle-{revision} {filler}end")
    };
    let record = |revision: u64, text: String| {
        let entry = rows::entry_mutation(
            "prompts",
            &yinz_types::internal_ids::HostId::new("test-host"),
            &RunEntry {
                revision,
                created_at_ms: Some(revision as i64),
                kind: RunEntryKind::Prompt,
                text,
                worker_id: None,
                conversation_turn_id: None,
                event_id: None,
                tool: None,
            },
        );
        data.plugin_data()
            .apply(project_data::store::SHARED, &[entry])
            .unwrap();
    };
    let count = WEB_PROMPTS as u64 + 1;
    (1..count).for_each(|revision| record(revision, long(revision)));
    record(count, "Run\nthe tests".into());
    let reply = |request: Value| {
        handle(
            &request.to_string(),
            true,
            ClientId::new(1),
            &ThreadSenders {
                context: Some(crate::test_env::test_context()),
                ..Default::default()
            },
            &data,
        )
    };

    let list = reply(json!({"op":"prompts"}));

    // The whole texts are two megabytes.
    assert!(list.to_string().len() < 64 * 1024);
    assert_eq!(list["ok"]["more"], true);
    let prompts = list["ok"]["prompts"].as_array().unwrap();
    assert_eq!(prompts.len(), WEB_PROMPTS);
    // A short one is complete, line breaks included.
    assert_eq!(prompts[0]["text"], "Run\nthe tests");
    assert!(prompts[0].get("preview").is_none());
    let newest = &prompts[1];
    assert!(newest.get("text").is_none());
    assert!(newest["preview"]
        .as_str()
        .unwrap()
        .starts_with(&format!("Review change {}. word", count - 1)));
    let whole = reply(json!({"op":"prompt_text","id":newest["id"]}));
    assert_eq!(whole["ok"]["text"], long(count - 1));

    // A search reaches past the list and shows where it matched.
    let found = reply(json!({"op":"prompts","query":"NEEDLE-1 review end"}));
    assert_eq!(found["ok"]["more"], false);
    let found = found["ok"]["prompts"].as_array().unwrap();
    assert!(found
        .iter()
        .all(|prompt| prompt["preview"].as_str().unwrap().contains("needle-1")));
    assert_eq!(
        reply(json!({"op":"prompt_text","id":found.last().unwrap()["id"]}))["ok"]["text"],
        long(1)
    );
    assert_eq!(
        reply(json!({"op":"prompt_text","id":i64::MAX}))["error"]["code"],
        "not_found"
    );

    // JSON writes a line break as two bytes, so this text fits a response only before encoding.
    record(
        count + 1,
        format!("large{}.", "\n".repeat(MAX_RESPONSE_BODY / 2)),
    );
    let large = reply(json!({"op":"prompts","query":"large"}));
    let id = &large["ok"]["prompts"][0]["id"];
    assert_eq!(
        reply(json!({"op":"prompt_text","id":id}))["error"]["code"],
        "failed"
    );
}

#[test]
fn web_agents_large_tool_group_fits_after_reader_enrichment() {
    use agent_proto::agents::{rows, RunEntry, RunEntryKind};
    use yinz_builtins::web_render;
    use yinz_types::agent::tool_capture;
    let (_dir, data) = data();
    let revisions: Vec<u64> = (1..=30).collect();
    let hook = json!({
        "hook_event_name": "PostToolUse",
        "tool_name": "shell",
        "tool_response": "abc ".repeat(10_000),
    })
    .try_into()
    .unwrap();
    let capture = tool_capture::prepare("codex", &hook).unwrap();
    assert_eq!(capture.output.as_ref().unwrap().text.len(), 40_000);
    let entries: Vec<_> = revisions
        .iter()
        .map(|&revision| {
            let mut tool = capture.clone();
            tool.name = format!("command-{revision:02}");
            rows::entry_mutation(
                "group",
                &yinz_types::internal_ids::HostId::new("test-host"),
                &RunEntry {
                    revision,
                    created_at_ms: None,
                    kind: RunEntryKind::ToolResult,
                    text: tool.text(),
                    worker_id: None,
                    conversation_turn_id: None,
                    event_id: None,
                    tool: Some(tool),
                },
            )
        })
        .collect();
    for batch in entries.chunks(5) {
        data.plugin_data()
            .apply(project_data::store::SHARED, batch)
            .unwrap();
    }
    let reply = handle(
        &json!({"op":"tools","run":"group","revisions":revisions}).to_string(),
        true,
        ClientId::new(1),
        &ThreadSenders {
            context: Some(crate::test_env::test_context()),
            ..Default::default()
        },
        &data,
    );
    let enriched = web_render::enrich_reader(&reply["ok"], web_render::reader).unwrap();
    assert!(enriched.to_string().len() <= 4 * 1024 * 1024);
    for field in ["markdown", "tool", "html"] {
        let text = enriched[field].as_str().unwrap();
        assert!(text.contains("incomplete tool preview"));
        for revision in &revisions {
            assert!(
                text.contains(&format!("command-{revision:02}")),
                "{field} {revision}"
            );
        }
    }
    assert_eq!(
        group_preview("a界b".into(), 3),
        "a\n[incomplete tool preview]"
    );
}

#[test]
fn web_agents_archive_adapter_pages_ties_nulls_workers_search_tools_and_live_delivery() {
    use agent_proto::agents::{rows, AgentRun, RunEntry, RunEntryKind, RunOutcome};
    use yinz_types::plugin_data::REV_ABSENT;
    let (_dir, data) = data();
    let entry = |rev: u64, kind, worker: Option<&str>| RunEntry {
        worker_id: worker.map(str::to_owned),
        conversation_turn_id: None,
        revision: rev,
        event_id: None,
        kind,
        text: format!("needle {rev}"),
        created_at_ms: if rev <= 2 {
            None
        } else {
            Some((rev / 2) as i64 * 1000)
        },
        tool: None,
    };
    let entries = (1..=80)
        .map(|rev| {
            entry(
                rev,
                if rev % 5 == 0 {
                    RunEntryKind::ToolCall
                } else {
                    RunEntryKind::Message
                },
                None,
            )
        })
        .chain((81..=84).map(|rev| entry(rev, RunEntryKind::Message, Some("worker"))))
        .collect();
    let run = AgentRun {
        id: "archive".into(),
        pane_id: 7,
        yinz_session_name: "stored".into(),
        host_id: yinz_types::internal_ids::HostId::new("test-host"),
        origin_run_id: Some("original".into()),
        previous_run_id: Some("previous".into()),
        start_cwd: None,
        session_id: "stored".into(),
        kind: "codex".into(),
        cwd: None,
        host: None,
        settings: Default::default(),
        bubblewrap: None,
        started_at_ms: 100,
        ended_at_ms: Some(200),
        outcome: RunOutcome::Completed,
        revision: 84,
        summarized_revision: 0,
        summary: None,
        entries,
    };
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &rows::run_mutations(&run, REV_ABSENT),
        )
        .unwrap();
    let call = |mut request: Value| {
        request["tz"] = json!("UTC");
        let response = handle(
            &request.to_string(),
            true,
            ClientId::new(1),
            &ThreadSenders {
                context: Some(crate::test_env::test_context()),
                ..Default::default()
            },
            &data,
        );
        assert!(response.get("ok").is_some(), "{request}: {response}");
        response["ok"].clone()
    };
    let mut page = call(json!({"op":"history","run":"archive"}));
    assert_eq!(page["previous_run"], "previous");
    assert_eq!(page["origin_run"], "original");
    assert_eq!(page["resumable"], false);
    let refresh = page["navigation"]["received"].clone();
    let mut seen = std::collections::BTreeSet::new();
    loop {
        for e in page["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["range"].is_null())
        {
            let rev = e["revision"].as_u64().unwrap();
            assert!(seen.insert(rev), "duplicate {rev}");
        }
        if page["earlier"] != true {
            break;
        }
        page = call(page["navigation"]["earlier"].clone());
    }
    assert_eq!(seen, (1..=80).filter(|rev| rev % 5 != 0).collect());
    let worker = call(json!({"op":"history","run":"archive","worker":"worker"}));
    let worker_revs: Vec<_> = worker["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["range"].is_null())
        .map(|e| e["revision"].as_u64().unwrap())
        .collect();
    assert_eq!(worker_revs, vec![81, 82, 83, 84]);
    let mut search = call(json!({"op":"history","run":"archive","query":"needle"}));
    let hit = search["events"][0]["request"].clone();
    assert_eq!(hit["op"], "hit");
    let context = call(hit);
    assert!(context["navigation"].get("context").is_some());
    call(context["navigation"]["context"].clone());
    call(context["navigation"]["latest"].clone());
    let mut hits = search["events"].as_array().unwrap().len();
    while !search["next_from"].is_null() {
        search = call(search["navigation"]["continue"].clone());
        hits += search["events"].as_array().unwrap().len();
    }
    assert_eq!(hits, 84);
    let reader = call(json!({"op":"tools","run":"archive","revisions":[5,10]}));
    assert!(reader["markdown"].as_str().unwrap().contains("needle 5"));
    assert!(reader["markdown"].as_str().unwrap().contains("needle 10"));
    let tools =
        call(json!({"op":"tools","run":"archive","range":{"start":null,"end":null,"worker":null}}));
    assert!(tools["header"].is_string());
    assert!(tools["page"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["revision"] == 5));
    // A later delivery revision can belong chronologically inside an older page.
    let mut late = entry(85, RunEntryKind::Message, None);
    late.created_at_ms = Some(6000);
    data.plugin_data()
        .apply(
            project_data::store::SHARED,
            &[rows::entry_mutation(&run.id, &run.host_id, &late)],
        )
        .unwrap();
    let delivery = call(refresh);
    assert!(delivery["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["revision"] == 85));
    assert!(!delivery["activity_ranges"].as_array().unwrap().is_empty());
    let utc = call(json!({"op":"history","run":"archive"}));
    let local = handle(
        r#"{"op":"history","run":"archive","tz":"America/Los_Angeles"}"#,
        true,
        ClientId::new(1),
        &ThreadSenders {
            context: Some(crate::test_env::test_context()),
            ..Default::default()
        },
        &data,
    );
    assert_ne!(utc["header"]["started"], local["ok"]["header"]["started"]);
}

#[test]
fn web_agents_peer_focus_requires_one_positive_reply_from_the_scanned_socket() {
    use nix::poll::{poll, PollFd, PollFlags};
    use std::os::{fd::AsFd, unix::net::UnixListener};
    use yinz_ipc::ipc::{ClientToServerMsg, IpcRecv, IpcSenderWithContext, ServerToClientMsg};

    let (_dir, data) = data();
    let directory = tempfile::tempdir().unwrap();
    let session = format!(
        "focus-{}",
        directory.path().file_name().unwrap().to_str().unwrap()
    );
    let socket = crate::test_env::test_paths()
        .socket_dir()
        .to_path_buf()
        .join(&session);
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let agent = live(&session, AgentState::Waiting, false);
    let reference = WebAgentRef {
        id: agent.peer_detail_id().unwrap(),
        kind: "codex".into(),
        session_id: "conversation".into(),
    };
    let input = json!({"op":"focus","agent":reference});
    // Keep the same snapshot as an older peer, a replacement and a verified
    // owner take turns listening at this path.
    for mode in [
        "refused",
        "older",
        "replacement",
        "unselectable",
        "silent",
        "verified",
    ] {
        let listener = (mode != "refused").then(|| UnixListener::bind(&socket).unwrap());
        if mode == "refused" {
            drop(UnixListener::bind(&socket).unwrap());
        }
        let (tx, rx) = channels::unbounded();
        let senders = ThreadSenders {
            context: Some(crate::test_env::test_context()),
            to_screen: Some(SenderWithContext::new(tx)),
            ..Default::default()
        };
        thread::scope(|scope| {
            let screen = scope.spawn(|| {
                let (ScreenInstruction::WebLiveAgents { reply }, _) =
                    rx.recv_timeout(Duration::from_secs(5)).unwrap()
                else {
                    panic!("expected snapshot")
                };
                reply.send(vec![agent.clone()]).unwrap();
            });
            let probe = listener.as_ref().map(|listener| {
                scope.spawn(|| {
                    let mut sockets = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
                    assert_eq!(poll(&mut sockets, 5000u16).unwrap(), 1);
                    let (connection, _) = listener.accept().unwrap();
                    let connection =
                        interprocess::os::unix::uds_local_socket::Stream::from(connection).into();
                    let mut sender = IpcSenderWithContext::<ServerToClientMsg>::new(connection);
                    let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
                    receiver
                        .set_recv_timeout(Some(Duration::from_secs(8)))
                        .unwrap();
                    let IpcRecv::Msg(ClientToServerMsg::AgentControl(request), _) =
                        receiver.recv_client_msg()
                    else {
                        panic!("expected verification probe")
                    };
                    assert_eq!(
                        request,
                        AgentRequest::WebPeerGuarded {
                            expected_instance: agent.peer_instance.clone().unwrap(),
                            pane_id: agent.pane.id,
                            expected_kind: reference.kind.clone(),
                            expected_session_id: reference.session_id.clone(),
                            action: WebAgentAction::VerifyFocus,
                        }
                    );
                    assert!(rx.try_recv().is_err(), "dispatch before verification");
                    let reply = match mode {
                        "older" => ServerToClientMsg::LogError {
                            lines: vec!["unsupported action".into()],
                        },
                        "replacement" => ServerToClientMsg::AgentControl(AgentResponse::new(
                            AgentOutcome::TargetChanged,
                        )),
                        "unselectable" => ServerToClientMsg::AgentControl(AgentResponse::new(
                            AgentOutcome::Rejected,
                        )),
                        "silent" => {
                            assert!(matches!(receiver.recv_client_msg(), IpcRecv::Eof));
                            return;
                        },
                        "verified" => {
                            ServerToClientMsg::AgentControl(AgentResponse::new(AgentOutcome::Ok))
                        },
                        _ => unreachable!(),
                    };
                    sender.send_server_msg(reply).unwrap();
                    if mode == "verified" {
                        let (
                            ScreenInstruction::WebFocusAgent {
                                agent: target,
                                owner,
                                peer_instance,
                                deadline,
                                reply,
                            },
                            _,
                        ) = rx.recv_timeout(Duration::from_secs(5)).unwrap()
                        else {
                            panic!("expected serving Screen focus")
                        };
                        assert_eq!(target, reference);
                        assert_eq!(owner, agent.tab_group_session);
                        assert_eq!(peer_instance, agent.peer_instance);
                        assert!(deadline > Instant::now());
                        reply.send(Ok(())).unwrap();
                    }
                })
            });
            let response = handle(&input.to_string(), true, ClientId::new(1), &senders, &data);
            screen.join().unwrap();
            if let Some(probe) = probe {
                probe.join().unwrap();
            }
            if mode == "verified" {
                assert_eq!(response["ok"], true);
            } else {
                assert_eq!(
                    response["error"]["code"],
                    if mode == "replacement" {
                        "target_changed"
                    } else {
                        "unavailable"
                    },
                    "{mode}"
                );
                assert!(rx.try_recv().is_err(), "{mode} routed to serving Screen");
            }
        });
        drop(listener);
        std::fs::remove_file(&socket).unwrap();
    }
    let mut renaming = agent;
    renaming.session = "previous-name".into();
    let response = with_snapshot(input, vec![renaming], &data);
    assert_eq!(response["error"]["code"], "unavailable");
    assert!(response["error"]["message"]
        .as_str()
        .unwrap()
        .contains("renamed session"));
}

#[test]
fn web_agents_peer_receive_deadline_bounds_cleanup_without_retrying() {
    use interprocess::local_socket::prelude::*;
    use yinz_ipc::ipc::{ClientToServerMsg, IpcRecv, IpcSenderWithContext, ServerToClientMsg};
    std::fs::create_dir_all(crate::test_env::test_paths().socket_dir()).unwrap();
    let directory = tempfile::tempdir_in(crate::test_env::test_paths().socket_dir()).unwrap();
    let session = format!(
        "{}-read",
        directory.path().file_name().unwrap().to_str().unwrap()
    );
    let socket = crate::test_env::test_paths()
        .socket_dir()
        .to_path_buf()
        .join(&session);
    let listener = yinz_ipc::consts::ipc_bind(&socket).unwrap();
    thread::scope(|scope| {
        let (done, result) = crossbeam::channel::bounded(1);
        let session = &session;
        scope.spawn(move || {
            let start = Instant::now();
            let request = AgentRequest::WebPeerGuarded {
                expected_instance: uuid::Uuid::new_v4().to_string(),
                pane_id: PaneId::Terminal(TerminalId::new(7)),
                expected_kind: "codex".into(),
                expected_session_id: "conversation".into(),
                action: WebAgentAction::Read { lines: 80 },
            };
            let response = palette_agents::control_peer(
                crate::test_env::test_paths().socket_dir(),
                &session.clone().into(),
                request,
                start + Duration::from_millis(250),
            );
            done.send((response, start.elapsed())).unwrap();
        });
        let connection = listener.accept().unwrap();
        let sender = IpcSenderWithContext::<ServerToClientMsg>::new(connection);
        let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
        receiver
            .set_recv_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        assert!(matches!(
            receiver.recv_client_msg(),
            IpcRecv::Msg(
                ClientToServerMsg::AgentControl(AgentRequest::WebPeerGuarded { .. }),
                _
            )
        ));
        // Keep the peer silent until the original deadline has ended the complete call.
        let (response, elapsed) = result.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(response.unwrap_err().contains("outcome unknown"));
        assert!(elapsed < Duration::from_secs(1));
    });
    drop(listener);
    if socket.exists() {
        std::fs::remove_file(socket).unwrap();
    }
}

#[test]
fn web_agents_slash_command_routing_preserves_text_and_complete_target() {
    for text in ["/plan", "/review argument", "/custom:command first\nsecond"] {
        let identity = json!({"id":"live:local:7","kind":"codex","session_id":"conversation"});
        let operation = Operation::parse(
            &json!({"op":"prompt", "agent":identity,
            "text":text, "submission_id":"command-route"})
            .to_string(),
        )
        .unwrap();
        let Operation::Prompt {
            agent,
            text: routed,
            submission_id,
        } = operation
        else {
            panic!("prompt routing")
        };
        assert_eq!(agent.kind, "codex");
        assert_eq!(agent.session_id, "conversation");
        assert_eq!(routed, text);
        assert_eq!(submission_id, "command-route");
    }
}

#[test]
fn web_agents_annotations_projection_validates_before_dispatch() {
    let exact = format!("x.{}", "a".repeat(126));
    for mut op in [json!({"op":"list"}), json!({"op":"history","run":"r"})] {
        for bad in [
            Value::Null,
            json!("a.b"),
            json!({}),
            json!([null]),
            json!(["a.b", "a.b"]),
            json!(["a"]),
            json!([".b"]),
            json!(["a."]),
            json!(["a..b"]),
            json!(["a.*"]),
            json!(["a.é"]),
            json!([format!("{exact}x")]),
            json!((0..9).map(|n| format!("a.{n}")).collect::<Vec<_>>()),
        ] {
            op["pane_annotation_keys"] = bad;
            assert_eq!(
                Operation::parse(&op.to_string()).unwrap_err().code,
                "invalid",
                "{op}"
            );
        }
        for valid in [
            json!([]),
            json!([exact, "A_-9.x-Y.z"]),
            json!((0..8).map(|n| format!("a.{n}")).collect::<Vec<_>>()),
        ] {
            op["pane_annotation_keys"] = valid;
            Operation::parse(&op.to_string()).unwrap();
        }
    }
    for bad in [
        json!({"op":"hit","run":"r","revision":1,"pane_annotation_keys":[]}),
        json!({"op":"list","can_read_pane_metadata":true}),
    ] {
        assert_eq!(
            Operation::parse(&bad.to_string()).unwrap_err().code,
            "invalid"
        );
    }
}

#[test]
fn web_agents_annotations_projection_uses_the_resolved_row_for_list_and_history() {
    let (_dir, data) = history_navigation_data();
    let mut local = live("alias", AgentState::Idle, true);
    let mut peer = live("alias", AgentState::Idle, false);
    peer.tab_group_session = "renamed".into();
    let mut replacement = live("alias", AgentState::Idle, false);
    replacement.pane.process.agent.as_mut().unwrap().session_id =
        Some("replacement-conversation".into());
    replacement.run = Some("replacement".into());
    for (a, marker) in [
        (&mut local, "local"),
        (&mut peer, "peer"),
        (&mut replacement, "replacement"),
    ] {
        a.pane.metadata.insert(
            "swamp.issue".into(),
            json!({"owner":marker,"flags":[true,1,null]}),
        );
        a.pane
            .metadata
            .insert("other.private".into(), json!("unrequested"));
    }
    for a in [&mut local, &mut peer] {
        a.pane.process.agent.as_mut().unwrap().session_id = None;
        a.run = None;
    }
    let mut legacy = peer.clone();
    legacy.peer_instance = None;
    let keys = json!(["swamp.issue", "missing.key"]);
    let selected = json!({"op":"list","pane_annotation_keys":keys});
    let peer_id = peer.peer_detail_id().unwrap();
    let replacement_id = replacement.peer_detail_id().unwrap();
    let mut expected = [
        (true, local.id.as_str()),
        (false, peer_id.as_str()),
        (false, replacement_id.as_str()),
        (false, ""),
    ];
    expected.sort_unstable();
    let mut snapshot = vec![local.clone(), peer.clone(), replacement.clone(), legacy];
    for _ in 0..2 {
        snapshot.reverse();
        let list = with_snapshot(selected.clone(), snapshot.clone(), &data);
        let rows = list["ok"]["agents"].as_array().unwrap();
        let mut identities: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    row["current_session"].as_bool().unwrap(),
                    row["ref"]["id"].as_str().unwrap(),
                )
            })
            .collect();
        identities.sort_unstable();
        assert_eq!(identities, expected);
        for row in rows {
            let id = row["ref"]["id"].as_str().unwrap();
            assert_eq!(row["id"], local.id);
            let owner = if row["current_session"] == true {
                &local
            } else if id.is_empty() {
                assert!(row.get("pane_annotations").is_none());
                continue;
            } else if id == peer_id {
                &peer
            } else {
                &replacement
            };
            assert_eq!(
                row["pane_annotations"],
                json!({"swamp.issue":owner.pane.metadata["swamp.issue"]})
            );
            assert_eq!(row["can_prompt"], owner.run.is_some());
            let page = history_navigation_page(
                json!({"op":"history","agent":id,"run":"run","query":"needle","pane_annotation_keys":keys}),
                Some(snapshot.clone()),
                &data,
            );
            assert_eq!(page["live"]["ref"], row["ref"]);
            assert_eq!(page["live"]["pane_annotations"], row["pane_annotations"]);
            assert_eq!(page["retargeted"], owner.run.is_some());
        }
    }
    for a in [local, peer] {
        let id = a.peer_detail_id().unwrap_or_else(|| a.id.clone());
        let history = json!({"op":"history","agent":id,"run":"run","pane_annotation_keys":keys});
        let dup = vec![a.clone(), a.clone()];
        let list = with_snapshot(selected.clone(), dup.clone(), &data);
        let rows = list["ok"]["agents"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(row["ref"]["id"], id);
            assert!(row.get("pane_annotations").is_none());
        }
        for rows in [dup, vec![]] {
            assert!(history_navigation_page(history.clone(), Some(rows), &data)["live"].is_null());
        }
        for op in [selected.clone(), history.clone()] {
            let reply = with_snapshot_from(
                op.clone(),
                vec![a.clone()],
                &data,
                false,
                ThreadSenders {
                    context: Some(crate::test_env::test_context()),
                    ..Default::default()
                },
            );
            let row = if op["op"] == "list" {
                &reply["ok"]["agents"][0]
            } else {
                &reply["ok"]["live"]
            };
            assert_eq!(row["ref"]["id"], id);
            assert!(row.get("pane_annotations").is_none());
        }
        let mut returned = a;
        returned.pane.metadata.clear();
        let page = history_navigation_page(history, Some(vec![returned.clone()]), &data);
        assert_eq!(page["live"]["ref"]["id"], id);
        assert!(page["live"].get("pane_annotations").is_none());
        let list = with_snapshot(selected.clone(), vec![returned], &data);
        assert_eq!(list["ok"]["agents"][0]["ref"]["id"], id);
        assert!(list["ok"]["agents"][0].get("pane_annotations").is_none());
    }
    for request in [
        json!({"op":"history","run":"run","pane_annotation_keys":keys}),
        json!({"op":"hit","run":"run","revision":101}),
    ] {
        assert!(history_navigation_page(request, None, &data)["live"].is_null());
    }
}

#[test]
fn web_agents_annotations_projection_limits_entries_before_delivery() {
    let (_dir, data) = history_navigation_data();
    let mut peer = live("peer", AgentState::Idle, false);
    let nested = |depth| (1..depth).fold(json!(null), |v, _| Value::Array(vec![v]));
    let exact = format!("{}é\n", "x".repeat(4090));
    assert_eq!(json!(exact).to_string().len(), 4096);
    for (key, value) in [
        ("k.d32", nested(32)),
        ("k.d33", nested(33)),
        ("k.deep", nested(70)),
        ("k.exact", json!(exact)),
        ("k.large", json!(format!("{exact}x"))),
        ("k.null", Value::Null),
    ] {
        peer.pane.metadata.insert(key.into(), value);
    }
    let keys = json!([
        "k.d32",
        "k.d33",
        "k.deep",
        "k.large",
        "k.exact",
        "k.null",
        "k.missing"
    ]);
    for op in [
        json!({"op":"list","pane_annotation_keys":keys}),
        json!({"op":"history","run":"run","query":"needle","agent":peer.peer_detail_id(),"pane_annotation_keys":keys}),
    ] {
        let local = live("local", AgentState::Idle, true);
        let reply = with_snapshot(op.clone(), vec![local, peer.clone()], &data);
        assert!(reply.get("ok").is_some(), "{reply}");
        let row = if op["op"] == "list" {
            let rows = reply["ok"]["agents"].as_array().unwrap();
            assert_eq!(rows.len(), 2);
            rows.iter().find(|r| r["current_session"] == false).unwrap()
        } else {
            &reply["ok"]["live"]
        };
        assert_eq!(
            row["pane_annotations"],
            json!({"k.d32":nested(32),"k.exact":exact,"k.null":null})
        );
    }
}

#[test]
fn web_agents_annotations_projection_admits_whole_entries_in_budget_order() {
    let mut a = live("local", AgentState::Idle, true);
    let keys = ["k.z", "k.a", "k.s"].map(str::to_owned);
    a.pane
        .metadata
        .insert(keys[0].clone(), json!("x".repeat(4094)));
    let base = json!({"k.z":a.pane.metadata["k.z"],"k.a":""})
        .to_string()
        .len();
    let project = |a: &WebLiveAgent, keys: &[String], remaining: &mut usize| {
        let mut row = json!({"id":"x"});
        let before = row.to_string().len();
        let budget = *remaining;
        project_annotations(&mut row, a, keys, remaining);
        assert_eq!(row.to_string().len() - before, budget - *remaining);
        row
    };
    for extra in [0, 1] {
        let mut remaining = ANNOTATION_RESPONSE_BYTES;
        a.pane
            .metadata
            .insert(keys[1].clone(), json!("y".repeat(8192 - base + extra)));
        a.pane.metadata.insert(keys[2].clone(), json!(null));
        let row = project(&a, &keys, &mut remaining);
        if extra == 0 {
            assert_eq!(row["pane_annotations"].to_string().len(), 8192);
            assert!(row["pane_annotations"].get("k.s").is_none());
        } else {
            assert!(row["pane_annotations"].get("k.a").is_none());
            assert_eq!(row["pane_annotations"].get("k.s"), Some(&Value::Null));
            let row = project(&a, &[keys[1].clone(), keys[0].clone()], &mut remaining);
            assert!(row["pane_annotations"].get("k.z").is_none());
        }
    }
    // Construct eight sorted rows with exactly 8192 incremental bytes each.
    let (_dir, data) = data();
    let empty_b = json!({"k.z":a.pane.metadata["k.z"],"k.a":""});
    let overhead = json!({"id":"x","pane_annotations":empty_b})
        .to_string()
        .len()
        - json!({"id":"x"}).to_string().len();
    a.pane
        .metadata
        .insert(keys[1].clone(), json!("y".repeat(8192 - overhead)));
    for extra in [0, 1] {
        let mut rows = Vec::new();
        for i in (0..9).rev() {
            let mut row = a.clone();
            row.id = format!("live:local:{i}");
            row.pane.id = PaneId::Terminal(TerminalId::new(i));
            if i != 7 || extra == 0 {
                row.pane.metadata.remove("k.s");
            }
            if i == 7 && extra == 1 {
                row.pane
                    .metadata
                    .insert(keys[1].clone(), json!("y".repeat(8193 - overhead)));
            }
            rows.push(row);
        }
        let result = with_snapshot(
            json!({"op":"list","pane_annotation_keys":keys}),
            rows,
            &data,
        );
        let rows = result["ok"]["agents"].as_array().unwrap();
        let mut bytes = 0;
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row["id"], format!("live:local:{i}"));
            let mut ordinary = row.clone();
            ordinary.as_object_mut().unwrap().remove("pane_annotations");
            bytes += row.to_string().len() - ordinary.to_string().len();
        }
        assert!(bytes <= 65536);
        if extra == 0 {
            assert_eq!(bytes, 65536);
            assert!(rows[8].get("pane_annotations").is_none());
        } else {
            assert!(rows[7]["pane_annotations"].get("k.a").is_none());
            assert_eq!(rows[7]["pane_annotations"].get("k.s"), Some(&Value::Null));
        }
    }
}

#[test]
fn web_terminal_polling_and_admission_encode_the_same_bytes_as_native_reads() {
    use yinz_types::agent::control::TerminalFrame;

    let (_dir, data) = data();
    let agent = live("session", AgentState::Idle, true);
    let identity = json!({"id": agent.id, "kind": "codex", "session_id": "conversation"});
    let (tx, rx) = channels::unbounded();
    let senders = ThreadSenders {
        context: Some(crate::test_env::test_context()),
        to_screen: Some(SenderWithContext::new(tx)),
        ..Default::default()
    };
    let chunks = [&b"\x1b[H\xe2"[..], b"\x98\x83", b"\0\xff\x80", b""];
    thread::scope(|scope| {
        scope.spawn(|| {
            let next = || rx.recv_timeout(Duration::from_secs(5)).unwrap().0;
            let lookup = || {
                let ScreenInstruction::WebLiveAgents { reply } = next() else {
                    panic!("expected live agents lookup");
                };
                reply.send(vec![agent.clone()]).unwrap();
            };
            let answer = |bytes: &[u8], cursor: &str, expected| {
                let ScreenInstruction::AgentControlReply(
                    AgentRequest::WebGuarded { action, .. },
                    reply,
                ) = next()
                else {
                    panic!("expected guarded read");
                };
                assert_eq!(action, expected);
                reply
                    .send(AgentResponse {
                        terminal: Some(TerminalFrame {
                            cols: 80,
                            rows: 24,
                            cursor: cursor.into(),
                            snapshot: false,
                            snapshot_continues: false,
                            supports_kitty_keyboard_protocol: false,
                            data: bytes.to_vec(),
                        }),
                        ..AgentResponse::new(AgentOutcome::Ok)
                    })
                    .unwrap();
            };
            for _ in 0..2 {
                lookup();
                answer(
                    "\x1b[H☃".as_bytes(),
                    "g:6",
                    WebAgentAction::Terminal {
                        after: Some("g:0".into()),
                    },
                );
            }
            lookup();
            let mut offset = 6;
            for bytes in chunks {
                let after = Some(format!("g:{offset}"));
                offset += bytes.len();
                answer(
                    bytes,
                    &format!("g:{offset}"),
                    WebAgentAction::TerminalWait {
                        after,
                        wait_ms: 1000,
                    },
                );
            }
        });
        for op in ["terminal", "terminal_stream"] {
            let request = json!({"op":op, "agent":identity, "after":"g:0"});
            let reply = handle(
                &request.to_string(),
                true,
                ClientId::new(1),
                &senders,
                &data,
            );
            let frame = &reply["ok"]["response"]["terminal"];
            assert_eq!(frame["data"], "G1tI4piD", "{reply}");
            assert_eq!(frame["cursor"], "g:6");
        }
        let terminal = WebTerminal::open(identity, senders, Arc::new(data)).unwrap();
        let mut cursor = "g:6".to_owned();
        for bytes in chunks {
            let frame = terminal.read(Some(cursor), 1000).terminal.unwrap();
            assert_eq!(frame.data, bytes);
            cursor = frame.cursor;
        }
    });
}

#[test]
fn web_terminal_resolves_once_and_guards_every_read_and_write() {
    let (_dir, data) = data();
    let data = Arc::new(data);
    let agent = live("session", AgentState::Idle, true);
    let identity = json!({"id": agent.id, "kind": "codex", "session_id": "conversation"});
    let (tx, rx) = channels::unbounded();
    let senders = ThreadSenders {
        to_screen: Some(SenderWithContext::new(tx)),
        ..Default::default()
    };
    // Malformed references are refused before any screen lookup.
    for bad in [
        json!({"id": "x", "kind": "codex"}),
        json!({"id": "x", "kind": "codex", "session_id": " "}),
        json!({"id": "x", "kind": "codex", "session_id": "s", "extra": 1}),
    ] {
        let refusal = WebTerminal::open(bad, senders.clone(), data.clone())
            .err()
            .unwrap();
        assert_eq!(refusal.code, "invalid");
    }
    assert!(rx.try_recv().is_err());
    thread::scope(|scope| {
        let screen = scope.spawn(|| {
            let ScreenInstruction::WebLiveAgents { reply } =
                rx.recv_timeout(Duration::from_secs(5)).unwrap().0
            else {
                panic!("expected live agents lookup");
            };
            reply.send(vec![agent.clone()]).unwrap();
            let ScreenInstruction::AgentControlReply(
                AgentRequest::WebGuarded {
                    pane_id,
                    expected_kind,
                    expected_session_id,
                    action: WebAgentAction::TerminalWait { after, wait_ms },
                },
                reply,
            ) = rx.recv_timeout(Duration::from_secs(5)).unwrap().0
            else {
                panic!("expected a guarded terminal wait");
            };
            assert_eq!(pane_id, agent.pane.id);
            assert_eq!(
                (expected_kind.as_str(), expected_session_id.as_str()),
                ("codex", "conversation")
            );
            assert_eq!((after.as_deref(), wait_ms), (Some("g:1"), 15_000));
            reply.send(AgentResponse::new(AgentOutcome::Ok)).unwrap();
            let ScreenInstruction::AgentControlReply(
                AgentRequest::WebGuarded {
                    action: WebAgentAction::TerminalInput { .. },
                    ..
                },
                reply,
            ) = rx.recv_timeout(Duration::from_secs(5)).unwrap().0
            else {
                panic!("expected guarded terminal input without another lookup");
            };
            reply
                .send(AgentResponse::new(AgentOutcome::TargetChanged))
                .unwrap();
        });
        let terminal = WebTerminal::open(identity.clone(), senders.clone(), data.clone()).unwrap();
        assert_eq!(
            terminal.read(Some("g:1".into()), 15_000).outcome,
            AgentOutcome::Ok
        );
        let input = serde_json::from_value(json!("YQ==")).unwrap();
        assert_eq!(terminal.input(input).outcome, AgentOutcome::TargetChanged);
        screen.join().unwrap();
    });
    // An agent missing from the live snapshot refuses with target_changed.
    thread::scope(|scope| {
        scope.spawn(|| {
            let ScreenInstruction::WebLiveAgents { reply } =
                rx.recv_timeout(Duration::from_secs(5)).unwrap().0
            else {
                panic!("expected live agents lookup");
            };
            reply.send(vec![]).unwrap();
        });
        let refusal = WebTerminal::open(identity, senders.clone(), data.clone())
            .err()
            .unwrap();
        assert_eq!(refusal.code, "target_changed");
    });
}

#[test]
fn web_agent_card_mapping_only_emits_complete_bounded_displays() {
    let card: WebAgentCard = serde_json::from_value(json!({
        "section":"lab","id":"issue","key":"swamp.issue","badge":true,
        "label":[{"prefix":"#","field":"id"},{"prefix":" · ","field":"status"}],
        "link":{"page":"issues","field":"id"}
    }))
    .unwrap();
    let card = PublishedCard {
        plugin: yinz_types::internal_ids::PluginId::new(1),
        mapping: card,
        registration: "registration".into(),
        revision: uuid::Uuid::nil(),
    };
    let project = |issue: Value, remaining: &mut usize| {
        let mut row = json!({"state":"busy","pane_annotations":{"swamp.issue":issue,"other.private":"private"}});
        map_agent_cards(&mut row, std::slice::from_ref(&card), remaining);
        row
    };
    let valid = json!({"id":3618,"status":"triaged","extra":"private"});
    let expected = json!({"state":"busy","plugin_cards":[{
        "id":"issue","section":"lab","registration":"registration","text":"#3618 · triaged","badge":true,"path":"issues/3618"
    }]});
    let bare = json!({"state":"busy"});
    let mut remaining = expected.to_string().len() - bare.to_string().len();
    assert_eq!(project(valid.clone(), &mut remaining), expected);
    assert_eq!(remaining, 0);
    assert_eq!(project(valid, &mut remaining), bare);
    remaining = 1024;
    for issue in [
        Value::Null,
        json!("private"),
        json!({"id":"3618"}),
        json!({"id":false,"status":"yes"}),
        json!({"id":"../escape","status":"yes"}),
        json!({"id":1,"status":{"private":true}}),
        json!({"id":1,"status":"\n"}),
        json!({"id":3618,"status":"\u{feff}"}),
        json!({"id":3618,"status":" \u{feff} "}),
        json!({"id":1,"status":"x".repeat(128)}),
    ] {
        assert_eq!(project(issue, &mut remaining), bare);
    }
}

#[test]
fn web_inspector_matches_the_current_run_or_a_verified_agent_without_a_run() {
    let card = PublishedCard {
        plugin: yinz_types::internal_ids::PluginId::new(7),
        mapping: serde_json::from_value(json!({
            "section":"lab","id":"issue","key":"swamp.issue","badge":true,
            "label":[{"prefix":"#","field":"id"}],"link":{"page":"issues","field":"id"},
            "inspector_label":"Lab"
        }))
        .unwrap(),
        registration: "owner".into(),
        revision: uuid::Uuid::new_v4(),
    };
    let project = |verified: bool, run: Option<&str>, annotation: Value| {
        let mut row = json!({"can_prompt":verified,"ref":{"id":"pane"},"run":run,
            "pane_annotations":{"swamp.issue":annotation}});
        let mut remaining = ANNOTATION_RESPONSE_BYTES;
        map_agent_cards(&mut row, std::slice::from_ref(&card), &mut remaining);
        row["plugin_cards"][0]["inspector"].clone()
    };
    let unbound = json!({"id":42});
    let bound = json!({"id":42,"run":"run"});
    let tab = project(true, None, unbound.clone());
    assert_eq!(tab["publisher"], 7);
    assert_eq!(tab["label"], "Lab");
    assert!(project(false, None, unbound.clone()).is_null());
    assert!(project(true, Some("run"), unbound).is_null());
    assert!(project(true, None, bound.clone()).is_null());
    assert!(project(true, Some("old"), bound.clone()).is_null());
    assert!(project(true, Some("run"), bound).is_object());
    assert_ne!(tab, project(true, None, json!({"id":43})));
}

#[test]
fn web_agents_timeline_matches_only_verified_run_and_single_events() {
    let card: WebAgentCard = serde_json::from_value(json!({
        "section":"lab","id":"issue","key":"swamp.issue","badge":true,
        "label":[{"prefix":"#","field":"id"}],"link":{"page":"issues","field":"id"},
        "inspector_label":"Lab", "timeline":{"run_link":true,"event_field":"note"}
    }))
    .unwrap();
    let cards = [PublishedCard {
        plugin: yinz_types::internal_ids::PluginId::new(1),
        mapping: card,
        registration: "owner".into(),
        revision: uuid::Uuid::nil(),
    }];
    let mut agent = live("local", AgentState::Idle, true);
    let recorded = palette::RecordedConversation {
        run: "run".into(),
        host_id: yinz_types::internal_ids::HostId::new("test-host"),
        session: "local".into(),
        kind: "codex".into(),
        session_id: "conversation".into(),
    };
    agent.label_source.run = Some(palette::AgentRunSource {
        id: recorded.run.clone(),
        host_id: recorded.host_id.clone(),
        session: recorded.session.clone(),
        include_legacy: true,
    });
    let event = |revision: u64| {
        json!({"revision":revision,"revisions":[revision],"kind":"message",
        "request":{"op":"event","revision":revision,"run":"run"},"markdown":"unchanged"})
    };
    let mut page = json!({"run":"run","live":row(&agent,None),
        "events":[event(1),event(1),{"revision":2,"kind":"tools","range":{}},event(3),
                  event(4), event(5),event(6),event(7),event(8),event(9)],
        "suppressed_result_revisions":[4]});
    page["events"][3]["kind"] = json!("tool_call");
    page["events"][5]["request"]["run"] = json!("another");
    page["events"][6]["revisions"] = json!([6, 7]);
    let mut conflict = event(9);
    conflict["markdown"] = json!("conflict");
    page["events"].as_array_mut().unwrap().push(conflict);
    let metadata = json!({"id":42,"run":"run","private":"secret","events":[
        {"revision":1,"note":"<plain>"},{"revision":2,"note":"grouped"},
        {"revision":3,"note":"tool"},{"revision":4,"note":"suppressed"},
        {"revision":5,"note":"wrong run"},{"revision":6,"note":"multi"},
        {"revision":7,"note":"duplicate"},{"revision":7,"note":"again"},
        {"revision":8,"note":"x".repeat(129)},{"revision":9,"note":"ambiguous"},
        {"revision":10,"note":"off page"},{"revision":"1","note":"string"}
    ]});
    let project = |agent: &mut WebLiveAgent, metadata: Value, page: &Value| {
        agent.pane.metadata.insert("swamp.issue".into(), metadata);
        let mut result = page.clone();
        map_timeline(&mut result, agent, &recorded, &cards);
        let display = result.as_object_mut().unwrap().remove("plugin_timeline");
        assert_eq!(&result, page);
        display
    };
    let display = project(&mut agent, metadata.clone(), &page).unwrap();
    assert_eq!(display["run"], "run");
    assert_eq!(display["links"][0]["path"], "issues/42");
    let version = inspector_version(&cards[0], &page["live"], &display["links"][0]);
    assert_eq!(display["inspectors"], json!([version]));
    let group = &display["notes"][0];
    assert_eq!(
        group["events"],
        json!([{"revision":1,"text":"<plain>","version":group["versions"][0]}])
    );
    assert!(!display.to_string().contains("secret"));
    let mut earlier = page.clone();
    earlier["events"] = json!([event(10)]);
    let prior = project(&mut agent, metadata.clone(), &earlier).unwrap();
    assert_eq!(
        prior["notes"][0]["versions"],
        display["notes"][0]["versions"]
    );
    let mut changed = metadata.clone();
    changed["events"][0]["note"] = json!("updated");
    let next = project(&mut agent, changed, &earlier).unwrap();
    assert_ne!(prior["notes"][0]["versions"], next["notes"][0]["versions"]);
    for stale in [
        json!({"id":42}),
        json!({"id":42,"run":"old"}),
        json!({"id":42,"run":"run","extra":"x".repeat(4096)}),
    ] {
        assert!(project(&mut agent, stale, &page).is_none());
    }
    let mut unverified = agent.clone();
    unverified.label_source.run.as_mut().unwrap().session = "another".into();
    assert!(project(&mut unverified, metadata.clone(), &page).is_none());
    unverified.label_source.run.as_mut().unwrap().session = recorded.session.clone();
    unverified.label_source.run.as_mut().unwrap().host_id =
        yinz_types::internal_ids::HostId::new("another");
    assert!(project(&mut unverified, metadata.clone(), &page).is_none());
    let mut too_many = metadata.clone();
    too_many["events"] = json!(vec![json!({"revision":1,"note":"label"}); 17]);
    let link_only = project(&mut agent, too_many, &page).unwrap();
    assert_eq!(link_only["links"], display["links"]);
    assert_eq!(link_only["notes"], json!([]));
    // The pane still has the old run while the recorder processes a new report.
    for field in ["kind", "session_id"] {
        let mut reused = page.clone();
        reused["live"]["ref"][field] = json!("replacement");
        assert!(project(&mut agent, metadata.clone(), &reused).is_none());
    }
    agent.run = Some("replacement".into());
    assert!(project(&mut agent, metadata.clone(), &page).is_none());
    agent.run = None;
    assert!(project(&mut agent, metadata, &page).is_none());
}

#[test]
fn web_section_action_only_reads_an_exact_owned_visible_main_event() {
    let (_dir, data) = history_navigation_data();
    let mut source = palette::AgentRunSource {
        id: "run".into(),
        include_legacy: true,
        host_id: yinz_types::internal_ids::HostId::new("test-host"),
        session: "stored".into(),
    };
    let mut agent = WebAgentRef {
        id: "local".into(),
        kind: "codex".into(),
        session_id: "conversation".into(),
    };
    let read = |source: &palette::AgentRunSource, agent: &WebAgentRef, revision| {
        history::action_event(&data, source, agent, revision).unwrap()
    };
    assert_eq!(read(&source, &agent, 101).unwrap().text, "needle run 101");
    for invalid in [0, 99, 181, 220, u64::MAX] {
        assert!(read(&source, &agent, invalid).is_none());
    }
    agent.session_id = "new".into();
    assert!(read(&source, &agent, 101).is_none());
    agent.session_id = "conversation".into();
    source.session = "other".into();
    assert!(read(&source, &agent, 101).is_none());
    source.session = "stored".into();
    source.host_id = yinz_types::internal_ids::HostId::new("other");
    assert!(read(&source, &agent, 101).is_none());
}

pub(crate) fn card_selection(agent: &WebLiveAgent, cards: &[PublishedCard]) -> Value {
    let mut display = row(agent, None);
    let mut remaining = ANNOTATION_RESPONSE_BYTES;
    project_annotations(&mut display, agent, &["swamp.issue".into()], &mut remaining);
    map_agent_cards(&mut display, cards, &mut remaining);
    display["plugin_cards"][0]["action"]["selection"].clone()
}
