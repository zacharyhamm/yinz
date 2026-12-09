use super::*;
use serde_json::json;
use yinz_types::pane_id::PaneId;

#[test]
fn agent_output_accepts_closed_stdout_but_reports_other_write_errors() {
    struct FailingOutput {
        remaining: usize,
        error: std::io::ErrorKind,
    }
    impl Write for FailingOutput {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.remaining == 0 {
                return Err(self.error.into());
            }
            let written = bytes.len().min(self.remaining);
            self.remaining -= written;
            Ok(written)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(self.error.into())
        }
    }
    let mut response = AgentResponse::new(AgentOutcome::Ok);
    response.message = Some("the response".into());
    for json in [false, true] {
        // Fail before writing, during writing, or only when flushing.
        for remaining in [0, 5, usize::MAX] {
            for error in [
                std::io::ErrorKind::BrokenPipe,
                std::io::ErrorKind::PermissionDenied,
            ] {
                let result =
                    print_response(&response, json, &mut FailingOutput { remaining, error });
                if error == std::io::ErrorKind::BrokenPipe {
                    result.unwrap();
                } else {
                    assert_eq!(
                        result
                            .unwrap_err()
                            .downcast::<std::io::Error>()
                            .unwrap()
                            .kind(),
                        error
                    );
                }
            }
        }
    }
}

#[test]
fn prompt_inputs_normalize_newlines_and_require_safe_nonempty_content() {
    let prompt = "Review this diff:\n\t+added line";
    assert_eq!(
        read_prompt(Some(prompt.into()), None, &mut &b""[..]).unwrap(),
        prompt
    );
    assert_eq!(
        read_prompt(
            Some("Review this diff:\r\n\t+added line\r\n".into()),
            None,
            &mut &b""[..]
        )
        .unwrap(),
        prompt
    );
    assert_eq!(
        read_prompt(None, Some(Path::new("-")), &mut prompt.as_bytes()).unwrap(),
        prompt
    );
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), prompt).unwrap();
    assert_eq!(
        read_prompt(None, Some(file.path()), &mut &b""[..]).unwrap(),
        prompt
    );
    for invalid in ["", " \n\t", "x\u{1b}[201~\r", "x\0y", "x\u{7}y", "x\ry"] {
        assert!(read_prompt(Some(invalid.into()), None, &mut &b""[..]).is_err());
    }
    assert!(read_prompt(None, Some(Path::new("-")), &mut &b"\xff"[..]).is_err());
}

#[test]
fn prompt_sources_name_the_mistake() {
    let both = read_prompt(Some("text".into()), Some(Path::new("-")), &mut &b"x"[..])
        .unwrap_err()
        .to_string();
    assert_eq!(both, "pass prompt TEXT or --file PATH, not both");
    let neither = read_prompt(None, None, &mut &b""[..])
        .unwrap_err()
        .to_string();
    assert!(neither.contains("--file -"), "{neither}");
}

#[test]
fn prompt_request_ignores_preserve_draft_and_keeps_conversation_and_wait_deadline() {
    let (request, json, timeout) = request(
        Agent::Prompt {
            preserve_draft: true,
            target: "terminal_7".parse::<PaneId>().unwrap(),
            text: None,
            file: Some("-".into()),
            wait: true,
            timeout: None,
            conversation: Some("thread-7".into()),
            submission: Some("review-7".into()),
            json: true,
        },
        &mut &b"review the diff"[..],
    )
    .unwrap();
    assert!(matches!(
        &request,
        AgentRequest::Prompt {
            preserve_draft: false,
            ..
        }
    ));
    assert!(json);
    assert_eq!(timeout, Duration::from_secs(600));
    assert!(
        matches!(request, AgentRequest::Prompt { prompt, wait: true, timeout_ms: 600_000, expected_session_id: Some(id), submission_id: Some(submission), .. }
        if prompt == "review the diff" && id == "thread-7" && submission == "review-7")
    );
    assert!(timeout_millis(Duration::from_micros(1)).is_err());
}

#[test]
fn submission_identity_survives_request_preparation_and_waits_select_the_exact_turn() {
    use clap::Parser;
    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: Agent,
    }
    let mut command = Cli::try_parse_from(["agent", "prompt", "7", "review the diff", "--json"])
        .unwrap()
        .command;
    let id = submission_id(&mut command).unwrap();
    assert!(uuid::Uuid::parse_str(&id).is_ok());
    assert_eq!(submission_id(&mut command).as_deref(), Some(id.as_str()));
    let (request, _, _) = request(command, &mut &b""[..]).unwrap();
    assert!(
        matches!(request, AgentRequest::Prompt { submission_id: Some(submitted), .. } if submitted == id)
    );

    let args = Cli::try_parse_from([
        "agent",
        "wait",
        "7",
        "--submission",
        &id,
        "--conversation",
        "conversation-7",
        "--timeout",
        "2m",
        "--json",
    ])
    .unwrap();
    let (request, json, timeout) = super::request(args.command, &mut &b""[..]).unwrap();
    assert!(json);
    assert_eq!(timeout, Duration::from_secs(120));
    assert!(matches!(request, AgentRequest::WaitTurn {
        pane_id, submission_id, expected_session_id: Some(conversation), timeout_ms: 120_000,
    } if pane_id.to_string() == "terminal_7" && submission_id == id && conversation == "conversation-7"));
}

#[test]
fn json_returns_copyable_spawn_target_and_preserves_operation_outcome() {
    let mut response = AgentResponse::new(AgentOutcome::NeedsInput);
    response.acknowledged = true;
    response.turn_id = Some("turn-1".into());
    response.submission_id = Some("submission-1".into());
    response.spawned = Some(yinz_types::agent::SpawnedAgent {
        pane_id: "terminal_7".parse().unwrap(),
        branch: Some("review-2".into()),
        cwd: Some("/repo/review-2".into()),
        occupied_by: vec!["terminal_3".parse().unwrap()],
        ..Default::default()
    });
    let mut output = Vec::new();
    print_response(&response, true, &mut output).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(value["outcome"], "needs_input");
    assert_eq!(value["acknowledged"], true);
    assert_eq!(value["turn_id"], "turn-1");
    assert_eq!(value["submission_id"], "submission-1");
    assert_eq!(value["spawned"]["pane_id"], "terminal_7");
    assert_eq!(value["spawned"]["occupied_by"], json!(["terminal_3"]));
    assert_eq!(value["spawned"]["branch"], "review-2");
}

#[test]
fn successful_read_prints_only_terminal_text_and_json_keeps_metadata() {
    use yinz_types::agent::control::AgentStatus;
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};
    let mut response = AgentResponse::new(AgentOutcome::Ok);
    response.message = Some("metadata must not contaminate terminal output".into());
    response.agents.push(AgentStatus {
        program_status: Default::default(),
        pane_id: "terminal_7".parse().unwrap(),
        session: "development".into(),
        host_id: "host".into(),
        tab_id: None,
        target: Default::default(),
        agent: AgentInfo {
            kind: "codex".into(),
            state: AgentState::Idle,
            source: AgentSource::Reported,
            detail: None,
            waiting_on: None,
            wait_reason: None,
            wait_needs_a_person: false,
            cwd: None,
            session_id: Some("conversation-7".into()),
            run_id: None,
        },
        cwd: None,
        branch: None,
        ready: true,
        not_ready_reason: None,
        status_available: true,
        prompt_supported: true,
        readiness: None,
        input_revision: None,
        is_suppressed: false,
        clear_draft_supported: false,
        background: false,
        background_tasks: Vec::new(),
    });
    for (text, expected) in [
        ("result\n> ", "result\n> \n"),
        ("result\n", "result\n"),
        ("  first\n\n \n  second", "  first\n\n \n  second\n"),
        ("", ""),
    ] {
        response.output = Some(text.into());
        let mut output = Vec::new();
        print_response(&response, false, &mut output).unwrap();
        assert_eq!(String::from_utf8(output).unwrap(), expected);

        let mut output = Vec::new();
        print_response(&response, true, &mut output).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["outcome"], "ok");
        assert_eq!(value["output"], text);
        assert_eq!(value["agents"][0]["pane_id"], "terminal_7");
    }
    response.output = None;
    for reason in [
        None,
        Some(yinz_types::agent::control::NotReadyReason::PromptUnsupported),
        Some(yinz_types::agent::control::NotReadyReason::NotIdle),
        Some(yinz_types::agent::control::NotReadyReason::PendingSubmission),
        Some(yinz_types::agent::control::NotReadyReason::UnconsumedInput),
    ] {
        response.agents[0].ready = reason.is_none();
        response.agents[0].not_ready_reason = reason;
        let mut text = Vec::new();
        print_response(&response, false, &mut text).unwrap();
        let text = String::from_utf8(text).unwrap();
        if let Some(reason) = reason {
            assert!(text.contains(&format!("not_ready_reason: {reason}")));
        } else {
            assert!(!text.contains("not_ready_reason"));
        }
        let mut json = Vec::new();
        print_response(&response, true, &mut json).unwrap();
        let decoded: AgentResponse = serde_json::from_slice(&json).unwrap();
        assert_eq!(decoded, response);
    }
}

#[test]
fn background_work_is_shown_with_how_to_get_its_answer() {
    let mut response = AgentResponse::new(AgentOutcome::Completed);
    response.message = Some("Started.".into());
    let mut output = Vec::new();
    print_response(&response, false, &mut output).unwrap();
    assert!(!String::from_utf8(output).unwrap().contains("background"));
    let mut json = Vec::new();
    print_response(&response, true, &mut json).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert!(value.get("background").is_none());

    let status: yinz_types::agent::control::AgentStatus = serde_json::from_value(json!({
        "pane_id": "terminal_7", "session": "s", "host_id": "h", "tab_id": null,
        "target": "Local", "cwd": null, "branch": null, "ready": true,
        "status_available": true, "prompt_supported": true,
        "agent": {"kind": "claude", "state": "Idle", "source": "Reported"},
    }))
    .unwrap();
    assert!(!status.background, "older servers omit the field");
    assert!(
        status.background_tasks.is_empty(),
        "older servers omit task IDs"
    );
    response
        .agents
        .push(yinz_types::agent::control::AgentStatus {
            background: true,
            background_tasks: vec!["bsi01ktyo".into(), "agent-2".into()],
            is_suppressed: true,
            ..status
        });
    response.background = true;
    response.background_tasks = vec!["bsi01ktyo".into(), "agent-2".into()];
    let mut output = Vec::new();
    print_response(&response, false, &mut output).unwrap();
    let text = String::from_utf8(output).unwrap();
    assert!(text.contains("  background: true\n  background_tasks: bsi01ktyo, agent-2\n"));
    assert!(text.contains("is_suppressed: true"));
    assert!(text.ends_with(
        "Started.\nBackground work is still running. `yinz agent wait terminal_7 --until idle` returns its final answer.\n"
    ));
    let mut json = Vec::new();
    print_response(&response, true, &mut json).unwrap();
    let decoded: AgentResponse = serde_json::from_slice(&json).unwrap();
    assert_eq!(decoded, response);
    let value: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(value["background_tasks"], json!(["bsi01ktyo", "agent-2"]));
    assert_eq!(
        value["agents"][0]["background_tasks"],
        json!(["bsi01ktyo", "agent-2"])
    );
}

#[test]
fn recovery_request_preserves_the_explicit_assertion_and_pinned_conversation() {
    let (request, json, _) = request(
        Agent::Recover {
            target: "terminal_7".parse().unwrap(),
            conversation: "conversation".into(),
            confirm_empty: true,
            interrupted: true,
            json: true,
        },
        &mut &b""[..],
    )
    .unwrap();
    assert!(json);
    assert!(
        matches!(request, AgentRequest::Recover { expected_session_id, confirm_empty: true, interrupted: true, .. } if expected_session_id == "conversation")
    );
}

fn spawn_args(flags: &[&str], input: serde_json::Value) -> serde_json::Value {
    use clap::Parser;
    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: Agent,
    }
    let cli = Cli::try_parse_from(
        ["agent", "spawn", "--file", "-"]
            .into_iter()
            .chain(flags.iter().copied()),
    )
    .unwrap();
    let (request, _, _) = request(cli.command, &mut input.to_string().as_bytes()).unwrap();
    serde_json::to_value(request).unwrap()["Launch"]["request"].clone()
}
#[test]
fn spawn_resolves_local_cwd_after_merging_flags_and_json() {
    let caller = std::env::current_dir().unwrap();
    for (flags, input, expected) in [
        (
            vec!["--cwd", "from-flags"],
            serde_json::json!({"cwd":"from-json"}),
            caller.join("from-flags"),
        ),
        (
            vec![],
            serde_json::json!({"cwd":"from-json"}),
            caller.join("from-json"),
        ),
        (
            vec!["--cwd", "/absolute"],
            serde_json::json!({}),
            std::path::PathBuf::from("/absolute"),
        ),
        (
            vec![],
            serde_json::json!({"cwd":"/absolute"}),
            std::path::PathBuf::from("/absolute"),
        ),
        (
            vec!["--remote-host", "ssh", "--cwd", "relative"],
            serde_json::json!({}),
            std::path::PathBuf::from("relative"),
        ),
        (
            vec![],
            serde_json::json!({"remote_host":"ssh","cwd":"/remote"}),
            std::path::PathBuf::from("/remote"),
        ),
        (
            vec![],
            serde_json::json!({"remote_host":null,"project":"work","cwd":"relative"}),
            caller.join("relative"),
        ),
    ] {
        assert_eq!(
            spawn_args(&flags, input)["cwd"],
            serde_json::json!(expected)
        );
    }
}

#[test]
fn spawn_rejects_opening_prompt_fields_in_json_including_null() {
    use clap::Parser;
    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: Agent,
    }
    for field in ["prompt", "reuse_prompt"] {
        for value in [serde_json::Value::Null, "act now".into()] {
            let cli = Cli::try_parse_from(["agent", "spawn", "--file", "-"]).unwrap();
            let source = serde_json::json!({"kind":"codex",field:value}).to_string();
            assert!(request(cli.command, &mut source.as_bytes())
                .unwrap_err()
                .to_string()
                .contains("spawn does not accept"));
        }
    }
}

#[test]
fn allowing_yinz_opens_only_a_codex_sandbox() {
    let mut spec = AgentSpawnSpec {
        kind: Some("codex".into()),
        args: vec!["--search".into()],
        ..Default::default()
    };
    allow_sandboxed_yinz(&mut spec).unwrap();
    assert_eq!(
        spec.args,
        [
            "--search",
            "-c",
            "sandbox_workspace_write.network_access=true"
        ]
    );
    for kind in [Some("claude"), None] {
        let mut spec = AgentSpawnSpec {
            kind: kind.map(Into::into),
            ..Default::default()
        };
        assert_eq!(
            allow_sandboxed_yinz(&mut spec).unwrap_err().to_string(),
            "--allow-yinz applies only to Codex launches (--kind codex or a Codex command)"
        );
        assert!(spec.args.is_empty());
    }
    for (kind, command) in [(Some(" CODEX "), None), (None, Some("/opt/bin/codex"))] {
        let mut spec = AgentSpawnSpec {
            kind: kind.map(Into::into),
            command: command.map(Into::into),
            ..Default::default()
        };
        allow_sandboxed_yinz(&mut spec).unwrap();
        assert_eq!(
            spec.args,
            ["-c", "sandbox_workspace_write.network_access=true"]
        );
    }
}

#[test]
fn spawn_json_keeps_command_arguments_environment_and_flag_overrides() {
    let launch = spawn_args(
        &["--model", "from-flag"],
        serde_json::json!({
            "command":"/opt/bin/claude.js", "args":["--verbose"], "env":{"TEST":"value"},
            "hooks":false, "model":"from-json"
        }),
    );
    assert_eq!(launch["spec"]["command"], "/opt/bin/claude.js");
    assert_eq!(launch["spec"]["args"], serde_json::json!(["--verbose"]));
    assert_eq!(launch["spec"]["env"]["TEST"], "value");
    assert_eq!(launch["spec"]["hooks"], false);
    assert_eq!(launch["spec"]["model"], "from-flag");
}

#[test]
fn clear_draft_request_preserves_authorized_revision_and_deadline() {
    let (request, json, timeout) = request(
        Agent::ClearDraft {
            target: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7)),
            conversation: "conversation".into(),
            input_revision: 42,
            confirm_discard: true,
            interrupted: true,
            timeout: Duration::from_secs(7),
            json: true,
        },
        &mut &b""[..],
    )
    .unwrap();
    assert!(json);
    assert_eq!(timeout, Duration::from_secs(7));
    assert!(matches!(request, AgentRequest::ClearDraft {
        expected_session_id, input_revision: 42, confirm_discard: true,
        interrupted: true, timeout_ms: 7000, ..
    } if expected_session_id == "conversation"));
}

#[test]
fn spawn_tab_file_forms_and_cli_placement_precedence() {
    for (flags, input, expected) in [
        (
            vec!["--stack-for-ref", "123456abcdef"],
            json!({}),
            json!({"controller_ref":{"reference":"123456abcdef","stack":true}}),
        ),
        (
            vec!["--tab-for-ref", "123456abcdef"],
            json!({}),
            json!({"controller_ref":{"reference":"123456abcdef","stack":false}}),
        ),
        (vec![], json!({}), json!("automatic")),
        (vec![], json!({"suppressed": false}), json!("automatic")),
        (
            vec![],
            json!({"suppressed": true}),
            json!({"suppressed": null}),
        ),
        (
            vec![],
            json!({"suppressed": true, "tab": 0}),
            json!({"suppressed": 0}),
        ),
        (
            vec!["--suppressed"],
            json!({"new_tab": "ignored", "tab": "invalid"}),
            json!({"suppressed": null}),
        ),
        (
            vec!["--suppressed", "--tab", "7"],
            json!({"new_tab": true}),
            json!({"suppressed": 7}),
        ),
        (
            vec!["--tab", "7"],
            json!({"suppressed": true}),
            json!({"tab": 7}),
        ),
        (
            vec!["--new-tab"],
            json!({"suppressed": true}),
            json!({"new_tab": null}),
        ),
        (vec![], json!({"tab": 0}), json!({"tab": 0})),
        (vec![], json!({"new_tab": true}), json!({"new_tab": null})),
        (
            vec![],
            json!({"new_tab": "review"}),
            json!({"new_tab": "review"}),
        ),
        (
            vec![],
            json!({"tab": null, "new_tab": false}),
            json!("automatic"),
        ),
        (
            vec!["--tab", "7"],
            json!({"new_tab": "review"}),
            json!({"tab": 7}),
        ),
        (
            vec!["--new-tab"],
            json!({"tab": 7}),
            json!({"new_tab": null}),
        ),
        (
            vec!["--new-tab", "review"],
            json!({"tab": "invalid", "new_tab": 42}),
            json!({"new_tab": "review"}),
        ),
    ] {
        assert_eq!(spawn_args(&flags, input)["placement"], expected);
    }
}

#[test]
fn spawn_placement_waits_for_support_reply_before_sending_spawn() {
    use interprocess::local_socket::{prelude::*, GenericFilePath, ListenerOptions};
    use yinz_types::{agent::control::AgentPlacement, internal_ids::TabId};

    for placement in [
        AgentPlacement::ControllerStack(yinz_types::pane_id::PaneId::Terminal(
            yinz_types::internal_ids::TerminalId::new(1),
        )),
        AgentPlacement::Tab(TabId::new(7)),
        AgentPlacement::NewTab(Some("images".into())),
        AgentPlacement::Suppressed(None),
        AgentPlacement::Suppressed(Some(TabId::new(7))),
    ] {
        for new_project in [false, true] {
            for ack_first in [true, false] {
                for supported in [true, false] {
                    let dir = tempfile::tempdir().unwrap();
                    let path = dir.path().join("session.sock");
                    let listener = ListenerOptions::new()
                        .name(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
                        .create_sync()
                        .unwrap();
                    let request = if new_project {
                        AgentRequest::SpawnNewProject {
                            placement: placement.clone(),
                            spec: AgentSpawnSpec::default(),
                            name: "project".into(),
                            destination: "/projects/new".into(),
                        }
                    } else {
                        AgentRequest::Spawn {
                            placement: placement.clone(),
                            spec: AgentSpawnSpec::default(),
                            cwd: None,
                            project: None,
                            remote_host: None,
                        }
                    };
                    let (probe, token) = if matches!(placement, AgentPlacement::Suppressed(_)) {
                        (AgentRequest::SpawnSuppressedSupport, "agent-suppressed-v1")
                    } else if matches!(placement, AgentPlacement::ControllerStack(_)) {
                        (AgentRequest::SpawnStackSupport, "agent-controller-stack-v1")
                    } else {
                        (
                            AgentRequest::SpawnPlacementSupport,
                            "agent-tab-placement-v1",
                        )
                    };
                    let expected = request.clone();
                    let server = std::thread::spawn(move || {
                        let mut sender = IpcSenderWithContext::<ServerToClientMsg>::new(
                            listener.accept().unwrap(),
                        );
                        let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
                        receiver
                            .set_recv_timeout(Some(Duration::from_secs(5)))
                            .unwrap();
                        assert!(matches!(
                            receiver.recv_client_msg(),
                            IpcRecv::Msg(
                                ClientToServerMsg::AgentControl(actual),
                                _
                            ) if actual == probe
                        ));
                        let mut response = AgentResponse::new(AgentOutcome::Ok);
                        response.output = Some(
                            if supported {
                                token
                            } else {
                                "unsupported-token"
                            }
                            .into(),
                        );
                        // Deterministically exercise both router/screen scheduling orders.
                        if ack_first {
                            sender
                                .send_server_msg(ServerToClientMsg::UnblockInputThread)
                                .unwrap();
                        }
                        sender
                            .send_server_msg(ServerToClientMsg::AgentControl(response))
                            .unwrap();
                        if !ack_first && supported {
                            sender
                                .send_server_msg(ServerToClientMsg::UnblockInputThread)
                                .unwrap();
                        }
                        if supported {
                            assert!(
                                matches!(receiver.recv_client_msg(), IpcRecv::Msg(ClientToServerMsg::AgentControl(request), _) if request == expected)
                            );
                            sender
                                .send_server_msg(ServerToClientMsg::UnblockInputThread)
                                .unwrap();
                            sender
                                .send_server_msg(ServerToClientMsg::AgentControl(
                                    AgentResponse::new(AgentOutcome::Submitted),
                                ))
                                .unwrap();
                            assert!(matches!(
                                receiver.recv_client_msg(),
                                IpcRecv::Msg(ClientToServerMsg::ClientExited, _)
                            ));
                        } else {
                            assert!(
                                matches!(receiver.recv_client_msg(), IpcRecv::Eof),
                                "unsupported placement must not send a spawn"
                            );
                        }
                    });
                    let socket = yinz_ipc::consts::ipc_connect(&path).unwrap();
                    let result = exchange_on_socket(socket, request, Duration::from_secs(5));
                    server.join().unwrap();
                    if supported {
                        assert_eq!(result.unwrap().outcome, AgentOutcome::Submitted);
                    } else {
                        assert!(result
                            .unwrap_err()
                            .to_string()
                            .contains("spawn was not sent"));
                    }
                }
            }
        }
    }
}

#[test]
fn launch_transaction_capability_fails_closed_and_lost_reply_preserves_exact_identity() {
    use interprocess::local_socket::{prelude::*, GenericFilePath, ListenerOptions};
    use yinz_types::agent::launch::*;

    for supported in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("launch.sock");
        let listener = ListenerOptions::new()
            .name(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
            .create_sync()
            .unwrap();
        let request = LaunchRequest {
            placement: Default::default(),
            spec: AgentSpawnSpec::default(),
            cwd: None,
            project: None,
            remote_host: None,
            new_project: None,
            metadata: Default::default(),
        };
        // Pinned SHA-256 returned by v2 launch-status for this default request.
        let expected_digest = "6bee052ce2d0b8fd7c7e51a2fb017f389c4c70fbefc3ca8753bcaebf2d65405d";
        let server = std::thread::spawn(move || {
            let mut sender =
                IpcSenderWithContext::<ServerToClientMsg>::new(listener.accept().unwrap());
            let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
            receiver
                .set_recv_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            assert!(matches!(
                receiver.recv_client_msg(),
                IpcRecv::Msg(
                    ClientToServerMsg::AgentControl(AgentRequest::LaunchSupport),
                    _
                )
            ));
            let mut response = AgentResponse::new(AgentOutcome::Ok);
            response.output = Some(if supported { CAPABILITY } else { "legacy" }.into());
            response.server_instance = Some("server-under-test".into());
            sender
                .send_server_msg(ServerToClientMsg::AgentControl(response))
                .unwrap();
            if supported {
                let IpcRecv::Msg(
                    ClientToServerMsg::AgentControl(AgentRequest::Launch { launch_id, .. }),
                    _,
                ) = receiver.recv_client_msg()
                else {
                    panic!("versioned launch request missing");
                };
                assert!(launch_id.starts_with("server-under-test."));
                // Lose the reply after accepting the mutating request, deterministically.
                Some(launch_id)
            } else {
                assert!(matches!(receiver.recv_client_msg(), IpcRecv::Eof));
                None
            }
        });
        let result = exchange_on_socket(
            yinz_ipc::consts::ipc_connect(&path).unwrap(),
            AgentRequest::Launch {
                launch_id: String::new(),
                request,
            },
            Duration::from_secs(5),
        );
        let original = server.join().unwrap();
        if let Some(original) = original {
            let receipt = result.unwrap().launch.unwrap();
            assert_eq!(receipt.launch_id, original);
            assert_eq!(receipt.request_digest, expected_digest);
            assert_eq!(receipt.server_instance, "server-under-test");
            assert_eq!(receipt.outcome, LaunchOutcome::Unknown);
            assert_eq!(receipt.process, ProcessState::Unknown);
            assert_eq!(receipt.reason, Some(LaunchReason::TransportUnavailable));
        } else {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("launch was not sent"));
        }
    }
}

#[test]
fn spawn_rejects_unknown_fields_before_launch_regardless_of_permissions() {
    use clap::Parser;
    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: Agent,
    }
    for flags in [vec![], vec!["--permission-mode", "skip"]] {
        for field in ["firecracker", "unknown_option"] {
            for value in [serde_json::Value::Null, json!({})] {
                let cli = Cli::try_parse_from(
                    ["agent", "spawn", "--file", "-"]
                        .into_iter()
                        .chain(flags.iter().copied()),
                )
                .unwrap();
                let source = json!({"kind":"codex", "remote_host":null, field:value}).to_string();
                let error = request(cli.command, &mut source.as_bytes()).unwrap_err();
                assert!(format!("{error:#}").contains(&format!("unknown field `{field}`")));
            }
        }
    }
}

#[test]
fn spawn_preserves_supported_json_envelope_fields() {
    for placement in [json!({"tab":3}), json!({"new_tab":"review"})] {
        let mut input =
            json!({"kind":"codex", "project":"work", "remote_host":"build", "cwd":"relative"});
        input
            .as_object_mut()
            .unwrap()
            .extend(placement.as_object().unwrap().clone());
        let spawn = spawn_args(&[], input);
        assert_eq!(spawn["project"], "work");
        assert_eq!(spawn["remote_host"], "build");
        assert_eq!(spawn["cwd"], "relative");
        assert_eq!(spawn["spec"]["kind"], "codex");
    }
}

#[test]
fn bubblewrap_negotiation_requires_confirmation_before_spawn() {
    use interprocess::{
        local_socket::{prelude::*, GenericFilePath, ListenerOptions, Stream},
        TryClone,
    };
    use yinz_types::agent::control::AgentPlacement;

    for placement in [AgentPlacement::Automatic, AgentPlacement::NewTab(None)] {
        for reply in [
            "success",
            "wrong token",
            "missing token",
            "rejected",
            "disconnect",
            "malformed",
            "timeout",
            "placement rejected",
        ] {
            if reply == "placement rejected" && placement == AgentPlacement::Automatic {
                continue;
            }
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("session.sock");
            let listener = ListenerOptions::new()
                .name(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
                .create_sync()
                .unwrap();
            // Exercise the finalized JSON request, as well as combined placement negotiation.
            let mut request: AgentRequest = serde_json::from_value(json!({
                "Spawn": spawn_args(&[], json!({"bubblewrap": true})),
            }))
            .unwrap();
            let AgentRequest::Spawn {
                placement: target, ..
            } = &mut request
            else {
                panic!("expected spawn");
            };
            *target = placement.clone();
            let expected = request.clone();
            let explicit_placement = placement != AgentPlacement::Automatic;
            let server = std::thread::spawn(move || {
                let mut raw = listener.accept().unwrap();
                let mut sender =
                    IpcSenderWithContext::<ServerToClientMsg>::new(raw.try_clone().unwrap());
                let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
                receiver
                    .set_recv_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                if explicit_placement {
                    assert!(matches!(
                        receiver.recv_client_msg(),
                        IpcRecv::Msg(
                            ClientToServerMsg::AgentControl(AgentRequest::SpawnPlacementSupport),
                            _
                        )
                    ));
                    let mut response = AgentResponse::new(AgentOutcome::Ok);
                    response.output =
                        (reply != "placement rejected").then(|| "agent-tab-placement-v1".into());
                    sender
                        .send_server_msg(ServerToClientMsg::AgentControl(response))
                        .unwrap();
                    if reply == "placement rejected" {
                        assert!(matches!(receiver.recv_client_msg(), IpcRecv::Eof));
                        return;
                    }
                    sender
                        .send_server_msg(ServerToClientMsg::UnblockInputThread)
                        .unwrap();
                }
                assert!(matches!(
                    receiver.recv_client_msg(),
                    IpcRecv::Msg(
                        ClientToServerMsg::AgentControl(AgentRequest::SpawnBubblewrapSupport),
                        _
                    )
                ));
                sender
                    .send_server_msg(ServerToClientMsg::UnblockInputThread)
                    .unwrap();
                match reply {
                    "disconnect" => {
                        let Stream::UdSocket(socket) = &raw;
                        // Close only replies so we can still prove that no spawn arrives.
                        socket.inner().shutdown(std::net::Shutdown::Write).unwrap();
                    },
                    "malformed" => {
                        raw.write_all(&1u32.to_le_bytes()).unwrap();
                        raw.write_all(&[0xff]).unwrap();
                    },
                    "timeout" => {}, // Keep the connection open until the client's deadline.
                    _ => {
                        let mut response = AgentResponse::new(if reply == "rejected" {
                            AgentOutcome::Rejected
                        } else {
                            AgentOutcome::Ok
                        });
                        response.output = match reply {
                            "missing token" => None,
                            "wrong token" => Some("agent-bubblewrap-v2".into()),
                            _ => Some("agent-bubblewrap-v1".into()),
                        };
                        sender
                            .send_server_msg(ServerToClientMsg::AgentControl(response))
                            .unwrap();
                    },
                }
                if reply == "success" {
                    assert!(matches!(receiver.recv_client_msg(), IpcRecv::Msg(
                        ClientToServerMsg::AgentControl(request), _
                    ) if request == expected));
                    sender
                        .send_server_msg(ServerToClientMsg::UnblockInputThread)
                        .unwrap();
                    sender
                        .send_server_msg(ServerToClientMsg::AgentControl(AgentResponse::new(
                            AgentOutcome::Submitted,
                        )))
                        .unwrap();
                    assert!(matches!(
                        receiver.recv_client_msg(),
                        IpcRecv::Msg(ClientToServerMsg::ClientExited, _)
                    ));
                } else {
                    assert!(
                        matches!(receiver.recv_client_msg(), IpcRecv::Eof),
                        "{reply}: failed negotiation must not send a spawn"
                    );
                }
            });
            let socket = yinz_ipc::consts::ipc_connect(&path).unwrap();
            let started = Instant::now();
            let result = exchange_on_socket(socket, request, Duration::from_secs(5));
            server.join().unwrap();
            if reply == "success" {
                assert_eq!(result.unwrap().outcome, AgentOutcome::Submitted);
            } else {
                let error = result.unwrap_err().to_string();
                assert!(error.contains("spawn was not sent"), "{reply}: {error}");
                assert!(error.contains("restart the session"), "{reply}: {error}");
                if reply == "timeout" {
                    assert!(started.elapsed() >= Duration::from_secs(5));
                }
            }
        }
    }
}

#[test]
fn bubblewrap_spawn_cli_and_json_keep_the_opt_in() {
    use clap::Parser;
    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: Agent,
    }
    for (extra, input, expected) in [
        (vec![], "{}", false),
        (vec![], r#"{"bubblewrap":true}"#, true),
        (vec!["--bubblewrap"], r#"{"bubblewrap":false}"#, true),
    ] {
        let mut args = vec!["agent", "spawn", "--kind", "codex", "--file", "-"];
        args.extend(extra);
        let parsed = Cli::try_parse_from(args).unwrap();
        let (request, _, _) = request(parsed.command, &mut input.as_bytes()).unwrap();
        let AgentRequest::Launch { request, .. } = request else {
            panic!("expected transactional spawn");
        };
        assert_eq!(request.spec.bubblewrap, expected);
    }
}

#[test]
fn spawn_defaults_cwd_only_when_a_host_checkout_is_needed() {
    let caller = serde_json::json!(std::env::current_dir().unwrap());
    for input in [
        serde_json::json!({}),
        serde_json::json!({"cwd":null,"project":null,"remote_host":null}),
    ] {
        assert_eq!(spawn_args(&[], input)["cwd"], caller);
    }
    for input in [
        serde_json::json!({"project":"work","cwd":null}),
        serde_json::json!({"remote_host":"ssh","cwd":null}),
    ] {
        assert!(spawn_args(&[], input)["cwd"].is_null());
    }
    assert_eq!(
        spawn_args(&["--branch", "topic"], serde_json::json!({}))["cwd"],
        caller
    );
    assert_eq!(
        spawn_args(&[], serde_json::json!({"cwd":"/explicit"}))["cwd"],
        "/explicit"
    );
}

#[test]
fn new_project_spawn_merges_json_and_resolves_relative_destinations() {
    use clap::Parser;
    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: Agent,
    }
    for flags in [
        vec![],
        vec![
            "--new-project",
            "from-flags",
            "--destination",
            "flag-root",
            "--kind",
            "claude",
        ],
    ] {
        let cli = Cli::try_parse_from(
            ["agent", "spawn", "--file", "-", "--json"]
                .into_iter()
                .chain(flags.iter().copied()),
        )
        .unwrap();
        let input = json!({"kind":"codex","new_project":"from-json","destination":"json-root","new_tab":"worker","model":"test-model","env":{"TEST":"value"}});
        let (request, json, timeout) =
            request(cli.command, &mut input.to_string().as_bytes()).unwrap();
        assert!(json);
        assert_eq!(timeout, Duration::from_secs(120));
        let AgentRequest::Launch {
            request: launch, ..
        } = request
        else {
            panic!("expected new project launch")
        };
        let (name, destination) = launch.new_project.unwrap();
        let spec = launch.spec;
        let placement = launch.placement;
        assert_eq!(
            name,
            if flags.is_empty() {
                "from-json"
            } else {
                "from-flags"
            }
        );
        assert_eq!(
            destination,
            std::env::current_dir().unwrap().join(if flags.is_empty() {
                "json-root"
            } else {
                "flag-root"
            })
        );
        assert_eq!(
            spec.kind.as_deref(),
            Some(if flags.is_empty() { "codex" } else { "claude" })
        );
        assert_eq!(spec.model.as_deref(), Some("test-model"));
        assert_eq!(spec.env["TEST"], "value");
        assert_eq!(
            placement,
            yinz_types::agent::control::AgentPlacement::NewTab(Some("worker".into()))
        );
        let encoded = serde_json::to_value(&AgentRequest::SpawnNewProject {
            name,
            destination,
            spec,
            placement,
        })
        .unwrap();
        assert!(encoded.get("SpawnNewProject").is_some());
        assert!(encoded.get("Spawn").is_none());
        serde_json::from_value::<AgentRequest>(encoded).unwrap();
    }
}

#[test]
fn new_project_spawn_requires_a_pair_and_rejects_json_and_flag_conflicts() {
    use clap::Parser;
    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: Agent,
    }
    for input in [
        json!({"new_project":"work"}),
        json!({"destination":"/tmp/work"}),
    ] {
        let cli = Cli::try_parse_from(["agent", "spawn", "--file", "-"]).unwrap();
        assert!(request(cli.command, &mut input.to_string().as_bytes())
            .unwrap_err()
            .to_string()
            .contains("required together"));
    }
    for (field, flag, value) in [
        ("project", "--project", json!("old")),
        ("cwd", "--cwd", json!("/tmp")),
        ("remote_host", "--remote-host", json!("host")),
        ("branch", "--branch", json!("topic")),
        ("base", "--base", json!("main")),
        ("worktree", "--worktree", json!(false)),
        ("worktree_dir", "--worktree-dir", json!("worktrees")),
        ("reuse", "--reuse", json!(false)),
        ("resume", "--resume", json!("last")),
    ] {
        let mut input = json!({"new_project":"work","destination":"/tmp/work","kind":"codex"});
        input[field] = value.clone();
        let cli = Cli::try_parse_from(["agent", "spawn", "--file", "-"]).unwrap();
        let error = request(cli.command, &mut input.to_string().as_bytes())
            .unwrap_err()
            .to_string();
        assert!(error.contains(field), "{error}");
        let mut flags = vec![
            "agent".to_owned(),
            "spawn".to_owned(),
            "--new-project".to_owned(),
            "work".to_owned(),
            "--destination".to_owned(),
            "/tmp/work".to_owned(),
            flag.to_owned(),
        ];
        if flag != "--reuse" {
            flags.push(
                value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string()),
            );
        }
        assert!(Cli::try_parse_from(flags).is_err());
    }
    // A single flag can supply the other half of a JSON pair.
    let cli =
        Cli::try_parse_from(["agent", "spawn", "--file", "-", "--destination", "work"]).unwrap();
    let input = json!({"new_project":"work","kind":"claude"});
    assert!(matches!(
        request(cli.command, &mut input.to_string().as_bytes())
            .unwrap()
            .0,
        AgentRequest::Launch { .. }
    ));
}

#[test]
fn restart_cli_requires_session_and_passes_prompt_or_file() {
    use clap::Parser;
    use yinz_types::agent::control::AgentRestartSession;
    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: Agent,
    }
    for (mode, session) in [
        ("resume", AgentRestartSession::Resume),
        ("fresh", AgentRestartSession::Fresh),
    ] {
        let cli = Cli::try_parse_from([
            "agent",
            "restart",
            "terminal_7",
            "--session",
            mode,
            "--file",
            "-",
            "--json",
        ])
        .unwrap();
        let (request, json, _) = request(cli.command, &mut &b"Fix CI failures"[..]).unwrap();
        assert!(json);
        assert_eq!(
            request,
            AgentRequest::Restart {
                pane_id: "terminal_7".parse().unwrap(),
                prompt: Some("Fix CI failures".into()),
                session
            }
        );
    }
    assert!(Cli::try_parse_from(["agent", "restart", "7"]).is_err());
    assert!(Cli::try_parse_from(["agent", "restart", "7", "--session", "unknown"]).is_err());
    let cli = Cli::try_parse_from(["agent", "restart", "7", "--session", "fresh"]).unwrap();
    assert!(matches!(
        request(cli.command, &mut &b""[..]).unwrap().0,
        AgentRequest::Restart { prompt: None, .. }
    ));
}

#[test]
fn visibility_requests_preserve_the_conversation_pin() {
    let target = "terminal_7".parse().unwrap();
    for (command, expected) in [
        (
            Agent::Show {
                target,
                conversation: Some("conversation".into()),
                json: true,
            },
            AgentRequest::Show {
                pane_id: target,
                expected_session_id: Some("conversation".into()),
            },
        ),
        (
            Agent::Hide {
                target,
                conversation: Some("conversation".into()),
                json: true,
            },
            AgentRequest::Hide {
                pane_id: target,
                expected_session_id: Some("conversation".into()),
            },
        ),
    ] {
        let (actual, json, _) = request(command, &mut &b""[..]).unwrap();
        assert_eq!(actual, expected);
        assert!(json);
    }
}

#[test]
fn suppressed_json_rejects_new_tab_and_invalid_values_before_launch() {
    use clap::Parser;
    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: Agent,
    }
    for input in [
        json!({"suppressed": true, "new_tab": true}),
        json!({"suppressed": true, "new_tab": "review"}),
        json!({"suppressed": "true"}),
        json!({"suppressed": 1}),
        json!({"suppressed": true, "tab": "0"}),
    ] {
        for new_project in [false, true] {
            let mut input = input.clone();
            if new_project {
                input["new_project"] = json!("project");
                input["destination"] = json!("new-root");
            }
            let cli = Cli::try_parse_from(["agent", "spawn", "--file", "-"]).unwrap();
            assert!(
                request(cli.command, &mut input.to_string().as_bytes()).is_err(),
                "{input}"
            );
        }
    }
}

#[test]
fn remote_agent_spawn_needs_a_directory_on_the_remote_machine() {
    let absolute = Some(Path::new("/srv/project"));
    let relative = Some(Path::new("project"));
    assert!(check_remote_spawn_directory(absolute, false, false).is_ok());
    assert!(check_remote_spawn_directory(None, true, false).is_ok());
    assert!(check_remote_spawn_directory(None, false, true).is_ok());
    assert!(check_remote_spawn_directory(None, false, false).is_err());
    assert!(check_remote_spawn_directory(relative, true, false).is_err());
    // The pane's own machine resolves this one, as it does for a local session.
    assert!(check_remote_spawn_directory(relative, false, true).is_ok());
}

#[test]
fn closeout_request_translation_preserves_every_fence_field() {
    let fence = yinz_types::agent::control::CloseoutFence {
        server_instance: "incarnation".into(),
        pane_id: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7)),
        provider: "codex".into(),
        conversation: "conversation".into(),
        input_revision: 19,
        turn: "turn".into(),
    };
    let response = AgentResponse {
        closeout_target: Some(fence.clone()),
        ..Default::default()
    };
    let mut output = Vec::new();
    write_response(&response, true, &mut output).unwrap();
    let document: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(document["closeout_target"]["pane_id"], "terminal_7");
    let (from_cli_json, _, _) = request(
        Agent::CloseoutClose {
            fence: document["closeout_target"].to_string(),
            json: true,
        },
        &mut &b""[..],
    )
    .unwrap();
    assert_eq!(
        from_cli_json,
        AgentRequest::CloseoutClose {
            fence: fence.clone()
        }
    );
    output.clear();
    write_response(&response, false, &mut output).unwrap();
    let human_snapshot: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(human_snapshot["conversation"], "conversation");
    let (wire, json, _) = request(
        Agent::CloseoutClose {
            fence: serde_json::to_string(&fence).unwrap(),
            json: true,
        },
        &mut &b""[..],
    )
    .unwrap();
    assert_eq!(wire, AgentRequest::CloseoutClose { fence });
    assert!(json);
    assert!(request(
        Agent::CloseoutClose {
            fence: "{}".into(),
            json: true
        },
        &mut &b""[..]
    )
    .is_err());
    let (wire, _, _) = request(
        Agent::CloseoutSnapshot {
            target: PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7)),
            json: true,
        },
        &mut &b""[..],
    )
    .unwrap();
    assert!(matches!(wire, AgentRequest::CloseoutSnapshot { .. }));
}

#[test]
fn issue85_retained_completion_json_and_human_output_distinguish_past_execution() {
    let response: AgentResponse = serde_json::from_value(json!({
        "outcome":"completed","agents":[],"spawned":null,"output":null,
        "message":"DONE","acknowledged":true,"turn_id":null,"submission_id":"original",
        "retained_submission":{
            "server_instance":"server","session":"dev","pane_id":"terminal_7","kind":"claude",
            "cwd":"/work","conversation_id":"conversation","submission_id":"original",
            "turn_id":null,"prompt_id":"prompt","acknowledged":true,"prompt_delivery":"started",
            "outcome":"completed","message":"DONE","answered":true,"quiescent":true
        }
    }))
    .unwrap();
    let mut output = Vec::new();
    print_response(&response, true, &mut output).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(json["retained_submission"]["submission_id"], "original");
    assert_eq!(json["agents"], json!([]));
    output.clear();
    print_response(&response, false, &mut output).unwrap();
    let text = String::from_utf8(output).unwrap();
    assert!(text.contains("Retained completion"));
    assert!(text.contains("no live agent availability"));
}

#[test]
fn notify_if_yielded_cli_preserves_target_and_requires_one_guard() {
    use clap::Parser;
    use yinz_types::agent::control::{ControllerTarget, ControllerYield};
    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: Agent,
    }
    assert!(matches!(
        Cli::try_parse_from(["agent", "capture-controller", "--pane-ref", "123456abcdef"])
            .unwrap()
            .command,
        Agent::CaptureController { target: None, .. }
    ));
    let capture = Cli::try_parse_from([
        "agent",
        "capture-controller",
        "terminal_7",
        "--pane-ref",
        "123456abcdef",
        "--json",
    ])
    .unwrap();
    let (wire, json, _) = request(capture.command, &mut &b""[..]).unwrap();
    assert!(json);
    assert_eq!(
        wire,
        AgentRequest::CaptureController {
            pane_ref: "123456abcdef".into(),
            pane_id: "terminal_7".parse().unwrap(),
        }
    );
    let fence = json!({"server_instance":"s","pane_id":"terminal_7","provider":"pi","conversation":"c","turn":"t"}).to_string();
    let base = [
        "agent",
        "notify-if-yielded",
        "--pane-ref",
        "123456abcdef",
        "--fence",
        &fence,
        "--json",
        "Review",
    ];
    assert!(Cli::try_parse_from(base).is_err());
    assert!(Cli::try_parse_from(base.into_iter().chain([
        "--question-token",
        "q",
        "--input-revision",
        "4"
    ]))
    .is_err());
    for (flag, value, expected) in [
        (
            "--question-token",
            "q",
            ControllerYield::Question { token: "q".into() },
        ),
        (
            "--input-revision",
            "4",
            ControllerYield::Completion { input_revision: 4 },
        ),
    ] {
        let explicit = flag == "--question-token";
        let extra = explicit
            .then_some(["--expires-at-unix-ms", "123456789"])
            .into_iter()
            .flatten();
        let cli = Cli::try_parse_from(base.into_iter().chain([flag, value]).chain(extra)).unwrap();
        let before = std::time::UNIX_EPOCH.elapsed().unwrap() + Duration::from_secs(5);
        let (request, json, _) = request(cli.command, &mut &b""[..]).unwrap();
        let AgentRequest::NotifyIfYielded {
            expires_at_unix_ms, ..
        } = request
        else {
            panic!("unexpected request")
        };
        if explicit {
            assert_eq!(expires_at_unix_ms.get(), 123456789);
        } else {
            let after = std::time::UNIX_EPOCH.elapsed().unwrap() + Duration::from_secs(5);
            assert!((before.as_millis()..=after.as_millis())
                .contains(&u128::from(expires_at_unix_ms.get())));
        }
        assert!(json);
        assert_eq!(
            request,
            AgentRequest::NotifyIfYielded {
                pane_ref: "123456abcdef".into(),
                target: serde_json::from_str::<ControllerTarget>(&fence).unwrap(),
                expected,
                expires_at_unix_ms,
                message: "Review".into(),
            }
        );
    }
}
