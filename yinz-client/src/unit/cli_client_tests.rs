use crate::cli_client::{
    start_cli_client, start_events_client, start_subscribe_client, start_subscribe_client_at,
    StreamEnd,
};
use crate::os_input_output::ServerConnection;
use crate::session_target::SessionTarget;
use crate::test_support::FakeClientOsApi;
use yinz_cli::args::{EventsCli, SubscribeCli, SubscribeFormat};
use yinz_ipc::ipc::{
    ClientToServerMsg, ExitReason, IpcRecv, ServerToClientMsg, UNCONFIRMED_ACTION,
};
use yinz_types::input::actions::Action;

fn isolated_socket_dir() -> Option<tempfile::TempDir> {
    if yinz_test_support::reexec_test() {
        return None;
    }
    let directory = tempfile::tempdir().unwrap();
    // Even fake clients prepare the socket directory before connecting.
    unsafe { std::env::set_var("YINZ_SOCKET_DIR", directory.path()) };
    Some(directory)
}

fn pipe_action(payload: Option<String>) -> Action {
    Action::CliPipe {
        focus_plugin: false,
        pipe_id: "pipe".into(),
        name: None,
        payload,
        plugin: None,
        args: None,
        configuration: None,
        launch_new: false,
        skip_cache: false,
        floating: None,
        in_place: None,
        cwd: None,
        pane_title: None,
    }
}

#[test]
fn action_and_pipe_clients_fail_when_the_server_disconnects() {
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    for action in [Action::NoOp, pipe_action(Some("input".into()))] {
        let os = FakeClientOsApi::default();
        os.queue_server_hangup();
        // A broken implementation reaches this successful reply instead of
        // failing on EOF, so this regression does not itself spin forever.
        os.queue_from_server(ServerToClientMsg::Log { lines: vec![] });
        assert_eq!(
            start_cli_client(
                Box::new(os),
                &crate::test_support::test_paths(),
                &"test".into(),
                vec![action],
                None
            ),
            2
        );
    }
}

#[test]
fn streaming_clients_do_not_treat_a_malformed_message_as_eof() {
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    for events in [true, false] {
        let os = FakeClientOsApi::default();
        os.queue_malformed_from_server();
        os.queue_from_server(ServerToClientMsg::Exit {
            exit_reason: ExitReason::Normal,
        });
        os.queue_server_hangup();
        if events {
            start_events_client(
                Box::new(os.clone()),
                &crate::test_support::test_paths(),
                &"test".into(),
                EventsCli {
                    event_type: vec![],
                    filters: Default::default(),
                    text: false,
                },
            );
        } else {
            start_subscribe_client(
                Box::new(os.clone()),
                &crate::test_support::test_paths(),
                &"test".into(),
                SubscribeCli {
                    pane_id: vec!["1".into()],
                    scrollback: None,
                    format: SubscribeFormat::Raw,
                    ansi: false,
                },
            );
        }
        assert!(matches!(os.recv_from_server(), IpcRecv::Eof));
    }
}

#[test]
fn invalid_pipe_input_is_an_error_not_end_of_input() {
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    let os = FakeClientOsApi::default().with_stdin(vec![0xff]);
    assert_eq!(
        start_cli_client(
            Box::new(os.clone()),
            &crate::test_support::test_paths(),
            &"test".into(),
            vec![pipe_action(None)],
            None,
        ),
        2,
    );
    assert!(os.sent_messages().is_empty());
}

#[test]
fn pipe_output_accepts_closed_stdout_but_reports_other_write_errors() {
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    for (error, expected) in [
        (std::io::ErrorKind::BrokenPipe, 0),
        (std::io::ErrorKind::PermissionDenied, 2),
    ] {
        let os = FakeClientOsApi::default().with_stdout_error(error);
        os.queue_from_server(ServerToClientMsg::CliPipeOutput {
            pipe_name: "pipe".into(),
            output: "result".into(),
        });
        os.queue_from_server(ServerToClientMsg::UnblockCliPipeInput {
            pipe_name: "pipe".into(),
        });
        assert_eq!(
            start_cli_client(
                Box::new(os),
                &crate::test_support::test_paths(),
                &"test".into(),
                vec![pipe_action(Some("input".into()))],
                None,
            ),
            expected,
        );
    }
}

#[test]
fn action_and_pipe_logs_accept_closed_stdout_but_report_other_write_errors() {
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    for action in [Action::NoOp, pipe_action(Some("input".into()))] {
        for (error, expected) in [
            (None, 0),
            (Some(std::io::ErrorKind::BrokenPipe), 0),
            (Some(std::io::ErrorKind::PermissionDenied), 2),
        ] {
            let mut os = FakeClientOsApi::default().capturing_stdout();
            if let Some(error) = error {
                os = os.with_stdout_error(error);
            }
            os.queue_from_server(ServerToClientMsg::Log {
                lines: vec!["first".into(), "second".into()],
            });
            os.queue_from_server(ServerToClientMsg::UnblockInputThread);
            assert_eq!(
                start_cli_client(
                    Box::new(os.clone()),
                    &crate::test_support::test_paths(),
                    &"test".into(),
                    vec![action.clone()],
                    None
                ),
                expected,
            );
            if error.is_none() {
                assert_eq!(os.stdout_bytes(), b"first\nsecond\n");
            }
        }
    }
}

#[test]
fn an_action_error_before_its_unblock_exits_non_zero() {
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    let os = FakeClientOsApi::default().capturing_stdout();
    os.queue_from_server(ServerToClientMsg::LogError {
        lines: vec!["Arrange panes by project was removed.".into()],
    });
    os.queue_from_server(ServerToClientMsg::UnblockInputThread);
    assert_eq!(
        start_cli_client(
            Box::new(os.clone()),
            &crate::test_support::test_paths(),
            &"test".into(),
            vec![Action::NoOp],
            None
        ),
        2,
    );
    assert!(os.stdout_bytes().is_empty());
}

/// A reply too large for one frame yields an error before the plugin's unblock.
#[test]
fn a_pipe_error_before_its_unblock_exits_non_zero() {
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    let os = FakeClientOsApi::default().capturing_stdout();
    os.queue_from_server(ServerToClientMsg::LogError {
        lines: vec!["too large".into()],
    });
    os.queue_from_server(ServerToClientMsg::UnblockCliPipeInput {
        pipe_name: "pipe".into(),
    });
    assert_eq!(
        start_cli_client(
            Box::new(os.clone()),
            &crate::test_support::test_paths(),
            &"test".into(),
            vec![pipe_action(Some("input".into()))],
            None,
        ),
        2,
    );
    assert!(os.stdout_bytes().is_empty());
}

#[test]
fn pipe_input_eof_waits_for_the_final_response() {
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    for input in ["", "input\n"] {
        let os = FakeClientOsApi::default()
            .with_stdin(input.as_bytes().to_vec())
            .capturing_stdout();
        let mut expected_payloads = vec![];
        if !input.is_empty() {
            os.queue_from_server(ServerToClientMsg::UnblockCliPipeInput {
                pipe_name: "pipe".into(),
            });
            expected_payloads.push(Some(input.to_owned()));
        }
        expected_payloads.push(None);
        os.queue_from_server(ServerToClientMsg::CliPipeOutput {
            pipe_name: "pipe".into(),
            output: "final result".into(),
        });
        os.queue_from_server(ServerToClientMsg::UnblockCliPipeInput {
            pipe_name: "pipe".into(),
        });
        assert_eq!(
            start_cli_client(
                Box::new(os.clone()),
                &crate::test_support::test_paths(),
                &"test".into(),
                vec![pipe_action(None)],
                None,
            ),
            0,
        );
        let payloads: Vec<_> = os
            .sent_messages()
            .into_iter()
            .filter_map(|message| match message {
                ClientToServerMsg::Action {
                    action: Action::CliPipe { payload, .. },
                    ..
                } => Some(payload),
                _ => None,
            })
            .collect();
        assert_eq!(payloads, expected_payloads);
        assert_eq!(os.stdout_bytes(), b"final result");
    }
}

fn pane_update(id: &str) -> ServerToClientMsg {
    ServerToClientMsg::PaneRenderUpdate {
        pane_id: id.parse().unwrap(),
        viewport: vec!["visible".into(), "".into()],
        scrollback: Some(vec!["history".into()]),
        is_initial: true,
    }
}

fn subscribe(os: &FakeClientOsApi, format: SubscribeFormat, panes: &[&str]) {
    os.queue_server_hangup();
    let end = start_subscribe_client_at(
        Box::new(os.clone()),
        &SessionTarget {
            name: "test".into(),
            socket: "fake".into(),
        },
        SubscribeCli {
            pane_id: panes.iter().map(|id| id.to_string()).collect(),
            scrollback: Some(1),
            format,
            ansi: false,
        },
    );
    assert_eq!(end, StreamEnd::Finished);
    assert!(matches!(
        os.sent_messages().last(),
        Some(ClientToServerMsg::ClientExited)
    ));
}

#[test]
fn subscribe_stops_at_the_first_broken_write() {
    for (format, first) in [
        (SubscribeFormat::Raw, pane_update("1")),
        (SubscribeFormat::Json, pane_update("1")),
        (
            SubscribeFormat::Json,
            ServerToClientMsg::SubscribedPaneClosed {
                pane_id: "1".parse().unwrap(),
            },
        ),
    ] {
        let os = FakeClientOsApi::default()
            .capturing_stdout()
            .with_stdout_error(std::io::ErrorKind::BrokenPipe);
        os.queue_from_server(first);
        os.queue_from_server(pane_update("2"));
        subscribe(&os, format, &["1", "2"]);
        assert_eq!(os.stdout_attempts.get().len(), 1);
        assert!(matches!(
            os.recv_from_server(),
            IpcRecv::Msg(ServerToClientMsg::PaneRenderUpdate { pane_id, .. }, _)
                if pane_id == "2".parse().unwrap()
        ));
    }
}

#[test]
fn subscribe_preserves_scrollback_viewport_and_pane_closed_output() {
    for (format, expected) in [
        (SubscribeFormat::Raw, "history\nvisible\n\n"),
        (
            SubscribeFormat::Json,
            concat!(
                r#"{"event":"pane_update","pane_id":"terminal_1","viewport":["visible",""],"scrollback":["history"],"is_initial":true}"#,
                "\n",
                r#"{"event":"pane_closed","pane_id":"terminal_1"}"#,
                "\n",
            ),
        ),
    ] {
        let os = FakeClientOsApi::default().capturing_stdout();
        os.queue_from_server(pane_update("1"));
        os.queue_from_server(ServerToClientMsg::SubscribedPaneClosed {
            pane_id: "1".parse().unwrap(),
        });
        subscribe(&os, format, &["1"]);
        assert_eq!(os.stdout_bytes(), expected.as_bytes());
    }
}

#[test]
fn lifecycle_stream_shares_json_output_and_cleans_up_on_broken_stdout_or_eof() {
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    for text in [false, true] {
        for broken in [false, true] {
            let mut os = FakeClientOsApi::default().capturing_stdout();
            if broken {
                os = os.with_stdout_error(std::io::ErrorKind::BrokenPipe);
            }
            os.queue_from_server(ServerToClientMsg::EventUpdate {
                event_type: "agent_lifecycle".into(),
                event_json: r#"{"event_type":"ready"}"#.into(),
            });
            os.queue_server_hangup();
            start_events_client(
                Box::new(os.clone()),
                &crate::test_support::test_paths(),
                &"test".into(),
                EventsCli {
                    event_type: vec!["agent_lifecycle".into()],
                    text,
                    filters: Default::default(),
                },
            );
            assert!(
                matches!(os.sent_messages().first(), Some(ClientToServerMsg::SubscribeToEvents { event_types, .. }) if event_types == &["agent_lifecycle"])
            );
            assert!(matches!(
                os.sent_messages().last(),
                Some(ClientToServerMsg::ClientExited)
            ));
            if !broken {
                if text {
                    assert_eq!(os.stdout_bytes(), b"session ready \n");
                } else {
                    assert_eq!(
                        os.stdout_bytes(),
                        b"{\"event\":\"agent_lifecycle\",\"payload\":{\"event_type\":\"ready\"}}\n"
                    );
                }
            }
        }
    }
}

#[test]
fn pipe_focus_survives_explicit_payload_stdin_and_eof() {
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    for focus in [false, true] {
        let os = FakeClientOsApi::default().with_stdin(b"chunk\n".to_vec());
        for _ in 0..3 {
            os.queue_from_server(ServerToClientMsg::UnblockCliPipeInput {
                pipe_name: "pipe".into(),
            });
        }
        let mut action = pipe_action(Some("explicit".into()));
        let Action::CliPipe { focus_plugin, .. } = &mut action else {
            unreachable!()
        };
        *focus_plugin = focus;
        assert_eq!(
            start_cli_client(
                Box::new(os.clone()),
                &crate::test_support::test_paths(),
                &"test".into(),
                vec![action],
                None
            ),
            0
        );
        let forwarded: Vec<_> = os
            .sent_messages()
            .into_iter()
            .filter_map(|message| {
                if let ClientToServerMsg::Action {
                    action:
                        Action::CliPipe {
                            payload,
                            focus_plugin,
                            ..
                        },
                    ..
                } = message
                {
                    Some((payload, focus_plugin))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            forwarded,
            vec![
                (Some("explicit".into()), focus),
                (Some("chunk\n".into()), focus),
                (None, focus)
            ]
        );
    }
}

fn new_tab(first_pane_unblock_condition: Option<yinz_types::data::UnblockCondition>) -> Action {
    Action::NewTab {
        layout_source: None,
        unresolved_layout_dir: None,
        tiled_layout: None,
        floating_layouts: vec![],
        swap_tiled_layouts: None,
        swap_floating_layouts: None,
        tab_name: None,
        should_change_focus_to_new_tab: true,
        cwd: None,
        initial_panes: None,
        first_pane_unblock_condition,
    }
}

fn log(line: &str) -> ServerToClientMsg {
    ServerToClientMsg::Log {
        lines: vec![line.into()],
    }
}

/// Runs `actions` against a server that answers with `replies`. Returns the exit status and
/// standard output.
fn run_actions(actions: Vec<Action>, replies: Vec<ServerToClientMsg>) -> (i32, String) {
    let os = FakeClientOsApi::default().capturing_stdout();
    for reply in replies {
        os.queue_from_server(reply);
    }
    let status = start_cli_client(
        Box::new(os.clone()),
        &crate::test_support::test_paths(),
        &"test".into(),
        actions,
        None,
    );
    (status, String::from_utf8(os.stdout_bytes()).unwrap())
}

/// Runs `cli_action` against a server that answers with `replies`. Returns the exit status, the
/// number of actions the command consists of and the actions that were sent.
fn run_command(
    cli_action: yinz_cli::args::CliAction,
    replies: Vec<ServerToClientMsg>,
) -> (i32, usize, Vec<Action>) {
    let actions = yinz_cli::actions::actions_from_cli(
        cli_action,
        yinz_cli::actions::PathResolution::Session,
        None,
    )
    .unwrap();
    let count = actions.len();
    let os = FakeClientOsApi::default();
    for reply in replies {
        os.queue_from_server(reply);
    }
    os.queue_server_hangup();
    let status = start_cli_client(
        Box::new(os.clone()),
        &crate::test_support::test_paths(),
        &"test".into(),
        actions,
        None,
    );
    let sent = os
        .sent_messages()
        .into_iter()
        .filter_map(|message| match message {
            ClientToServerMsg::Action { action, .. } => Some(action),
            _ => None,
        })
        .collect();
    (status, count, sent)
}

fn error(line: &str) -> ServerToClientMsg {
    ServerToClientMsg::LogError {
        lines: vec![line.into()],
    }
}

fn unconfirmed(action: &str) -> ServerToClientMsg {
    error(&format!("Action {action} {UNCONFIRMED_ACTION}"))
}

fn send_keys(pane_id: Option<&str>) -> yinz_cli::args::CliAction {
    yinz_cli::args::CliAction::SendKeys {
        keys: ["a", "b", "Enter"].map(String::from).to_vec(),
        pane_id: pane_id.map(String::from),
    }
}

/// A program that reads nothing leaves the first key unconfirmed, but queued. The keys after it
/// have to follow, or the program later reads half an answer.
#[test]
fn a_command_that_sends_input_goes_on_after_an_unconfirmed_part() {
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    use ServerToClientMsg::UnblockInputThread;

    for pane_id in [Some("terminal_1"), None] {
        // One key after another is unconfirmed, or the program reads again after the first.
        for confirmed_later in [false, true] {
            let mut replies = vec![unconfirmed("Write"), UnblockInputThread];
            for _ in 0..2 {
                if !confirmed_later {
                    replies.push(unconfirmed("Write"));
                }
                replies.push(UnblockInputThread);
            }
            let (status, count, sent) = run_command(send_keys(pane_id), replies);
            assert_eq!(status, 2);
            assert_eq!((count, sent.len()), (3, 3), "{sent:?}");
        }
    }

    // Clears the name, then sets the new one.
    let (status, count, sent) = run_command(
        yinz_cli::args::CliAction::RenameTab {
            name: "build".into(),
            tab_id: None,
        },
        vec![
            unconfirmed("TabNameInput"),
            UnblockInputThread,
            UnblockInputThread,
        ],
    );
    assert_eq!(status, 2);
    assert_eq!((count, sent.len()), (2, 2), "{sent:?}");
    assert!(
        matches!(&sent[1], Action::TabNameInput { input } if input == b"build"),
        "{sent:?}"
    );
}

/// A key that failed is lost, so the keys after it must not reach the program without it.
#[test]
fn a_failed_key_ends_send_keys() {
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    use ServerToClientMsg::UnblockInputThread;

    for earlier in [
        vec![UnblockInputThread],
        vec![unconfirmed("WriteToPaneId"), UnblockInputThread],
    ] {
        let mut replies = earlier;
        replies.extend([error("PTY write failed"), UnblockInputThread]);
        let (status, _, sent) = run_command(send_keys(Some("terminal_1")), replies);
        assert_eq!(status, 2);
        assert_eq!(sent.len(), 2, "{sent:?}");
    }
}

/// Whether the tab opened is not known, so the tabs after it are not requested.
#[test]
fn an_unconfirmed_tab_ends_a_layout() {
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    let (status, output) = run_actions(
        vec![new_tab(None), new_tab(None)],
        vec![
            unconfirmed("NewTab"),
            ServerToClientMsg::UnblockInputThread,
            log("2"),
            ServerToClientMsg::UnblockInputThread,
        ],
    );
    assert_eq!((status, output.as_str()), (2, ""));
}

/// The server answers a new tab with the tab's ID, its first pane's ID and an unblock. A layout of
/// several tabs is one action for each, and each has to read its own answer to the end.
#[test]
fn every_tab_of_a_layout_reads_its_own_answer() {
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    let created = |tab: usize| {
        [
            log(&tab.to_string()),
            log(&format!("terminal_{tab}")),
            ServerToClientMsg::UnblockInputThread,
        ]
    };
    let actions = |count: usize| {
        std::iter::repeat_with(|| new_tab(None))
            .take(count)
            .collect()
    };
    assert_eq!(
        run_actions(actions(1), created(1).into()),
        (0, "1\n".to_owned()),
        "one new tab prints its ID alone"
    );
    assert_eq!(
        run_actions(actions(4), (1..=4).flat_map(created).collect()),
        (0, "1\n2\n3\n4\n".to_owned())
    );
    // The second of three tabs is refused.
    let mut replies = Vec::from(created(1));
    replies.extend([
        ServerToClientMsg::LogError {
            lines: vec!["the tab could not be opened".into()],
        },
        ServerToClientMsg::UnblockInputThread,
    ]);
    replies.extend(created(3));
    assert_eq!(
        run_actions(actions(3), replies),
        (2, "1\n".to_owned()),
        "a tab that fails ends the command with its error"
    );
}

/// `new-tab --block-until-exit` waits for its command, so its status is the command's. The server
/// answers it as it answers a blocking pane.
#[test]
fn a_blocking_new_tab_exits_with_the_status_of_its_command() {
    use yinz_types::data::UnblockCondition;
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    for condition in [UnblockCondition::OnAnyExit, UnblockCondition::OnExitFailure] {
        assert_eq!(
            run_actions(
                vec![new_tab(Some(condition))],
                vec![
                    log("terminal_1"),
                    ServerToClientMsg::Exit {
                        exit_reason: ExitReason::CustomExitStatus(7),
                    },
                    ServerToClientMsg::UnblockInputThread,
                ],
            ),
            (7, "terminal_1\n".to_owned()),
            "{condition:?}"
        );
    }
}

fn exited(status: i32) -> ServerToClientMsg {
    ServerToClientMsg::Exit {
        exit_reason: ExitReason::CustomExitStatus(status),
    }
}

/// Every tab of a layout carries the blocking flag, so each command that succeeds makes room for
/// the next tab, and the first that fails ends the client with its status.
#[test]
fn blocking_tabs_open_one_after_another_until_a_command_fails() {
    use yinz_types::data::UnblockCondition;
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    let finished = |tab: usize, status| {
        [
            log(&format!("terminal_{tab}")),
            exited(status),
            ServerToClientMsg::UnblockInputThread,
        ]
    };
    let tabs = |count| vec![new_tab(Some(UnblockCondition::OnAnyExit)); count];
    for (statuses, expected) in [
        (vec![0, 0], (0, "terminal_1\nterminal_2\n")),
        (vec![0, 7, 0], (7, "terminal_1\nterminal_2\n")),
    ] {
        let replies = statuses
            .iter()
            .enumerate()
            .flat_map(|(index, status)| finished(index + 1, *status))
            .collect();
        assert_eq!(
            run_actions(tabs(statuses.len()), replies),
            (expected.0, expected.1.to_owned()),
            "{statuses:?}"
        );
    }
}

/// Servers send no `Exit` for a blocking tab whose command has no status: its pane was closed, or
/// a signal ended the command.
#[test]
fn a_blocking_new_tab_without_a_status_does_not_report_success() {
    use yinz_types::data::UnblockCondition;
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    assert_eq!(
        run_actions(
            vec![new_tab(Some(UnblockCondition::OnAnyExit)); 2],
            vec![
                // An unblock before the ID belongs to another pane.
                ServerToClientMsg::UnblockInputThread,
                log("terminal_1"),
                ServerToClientMsg::UnblockInputThread,
                log("terminal_2"),
                exited(0),
            ],
        ),
        (2, "terminal_1\n".to_owned())
    );
}

/// An action that ends its route, such as a session switch, closes the connection in place of the
/// unblock. A blocking command that loses its connection has no status.
#[test]
fn a_connection_that_ends_after_the_answer_fails_only_a_blocking_action() {
    use yinz_types::data::UnblockCondition;
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    for (action, expected) in [
        (Action::NoOp, 0),
        (new_tab(None), 0),
        (new_tab(Some(UnblockCondition::OnAnyExit)), 2),
        (blocking_pane(None), 2),
    ] {
        let name = action.to_string();
        let os = FakeClientOsApi::default().capturing_stdout();
        os.queue_from_server(log("answer"));
        os.queue_server_hangup();
        let status = start_cli_client(
            Box::new(os.clone()),
            &crate::test_support::test_paths(),
            &"test".into(),
            vec![action],
            None,
        );
        assert_eq!(status, expected, "{name}");
        assert_eq!(os.stdout_bytes(), b"answer\n", "{name}");
    }
}

/// Servers up to 0.1.3 also unblock a warp's client before the warp has its result.
#[test]
fn a_warp_reads_past_an_early_unblock_to_the_end_of_its_answer() {
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    let warp = || Action::WarpTab {
        tab_id: None,
        to_session: "other".into(),
    };
    let mut replies = vec![];
    for answer in ["first", "second"] {
        replies.extend([
            ServerToClientMsg::UnblockInputThread,
            log(answer),
            ServerToClientMsg::UnblockInputThread,
        ]);
    }
    assert_eq!(
        run_actions(vec![warp(), warp()], replies),
        (0, "first\nsecond\n".to_owned())
    );
}

fn blocking_pane(unblock_condition: Option<yinz_types::data::UnblockCondition>) -> Action {
    Action::NewBlockingPane {
        placement: Default::default(),
        pane_name: None,
        command: None,
        unblock_condition,
        near_current_pane: false,
        no_focus: false,
        tab_id: None,
    }
}

#[test]
fn a_conditional_blocking_pane_ignores_an_unrelated_panes_unblock() {
    use yinz_types::data::UnblockCondition;
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    for (condition, status) in [
        (UnblockCondition::OnExitSuccess, 0),
        (UnblockCondition::OnExitFailure, 7),
        (UnblockCondition::OnAnyExit, 3),
    ] {
        let action = blocking_pane(Some(condition));
        assert_eq!(
            run_actions(
                vec![action],
                vec![
                    ServerToClientMsg::UnblockInputThread,
                    log("terminal_1"),
                    exited(status),
                ],
            ),
            (status, "terminal_1\n".to_owned()),
        );
    }
}

/// Servers up to 0.1.3 answer a blocking pane that ended without an exit status with its ID and
/// the router's unblock, and nothing after that.
#[test]
fn a_blocking_pane_without_an_exit_ends_at_the_unblock_that_follows_its_id() {
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    let os = FakeClientOsApi::default().capturing_stdout();
    // An unblock before the ID belongs to another pane.
    os.queue_from_server(ServerToClientMsg::UnblockInputThread);
    os.queue_from_server(log("terminal_1"));
    os.queue_from_server(ServerToClientMsg::UnblockInputThread);
    // A client that reads on ends here instead of never.
    os.queue_server_hangup();
    let status = start_cli_client(
        Box::new(os.clone()),
        &crate::test_support::test_paths(),
        &"test".into(),
        vec![blocking_pane(None)],
        None,
    );
    assert_eq!(os.stdout_bytes(), b"terminal_1\n");
    assert_ne!(status, 0, "the command did not finish");
    assert!(
        matches!(os.recv_from_server(), IpcRecv::Eof),
        "the client read past the end of its answer"
    );
}

/// A session that ends tells everyone connected so, without a word about their commands. A script
/// that goes on after a successful blocking run must not go on then. For an action that ends the
/// session itself, the same message is the success it waits for.
#[test]
fn only_a_blocking_pane_fails_when_the_session_ends_before_its_answer() {
    let Some(_socket_dir) = isolated_socket_dir() else {
        return;
    };
    for (action, expected) in [(blocking_pane(None), 2), (Action::Quit, 0)] {
        for exit_reason in [ExitReason::Normal, ExitReason::KickedByHost] {
            let what = format!("{action}: {exit_reason:?}");
            let os = FakeClientOsApi::default();
            os.queue_from_server(ServerToClientMsg::Exit { exit_reason });
            os.queue_server_hangup();
            let status = start_cli_client(
                Box::new(os),
                &crate::test_support::test_paths(),
                &"test".into(),
                vec![action.clone()],
                None,
            );
            assert_eq!(status, expected, "{what}");
        }
    }
}
