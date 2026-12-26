use crate::cli_client::{start_cli_client, start_events_client, start_subscribe_client};
use crate::os_input_output::ServerConnection;
use crate::test_support::FakeClientOsApi;
use yinz_cli::args::{EventsCli, SubscribeCli, SubscribeFormat};
use yinz_ipc::ipc::{ClientToServerMsg, ExitReason, IpcRecv, ServerToClientMsg};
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

fn log(line: &str) -> ServerToClientMsg {
    ServerToClientMsg::Log {
        lines: vec![line.into()],
    }
}

fn blocking_pane() -> Action {
    Action::NewBlockingPane {
        placement: Default::default(),
        pane_name: None,
        command: None,
        unblock_condition: None,
        near_current_pane: false,
        no_focus: false,
        tab_id: None,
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
        vec![blocking_pane()],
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
    for (action, expected) in [(blocking_pane(), 2), (Action::Quit, 0)] {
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
