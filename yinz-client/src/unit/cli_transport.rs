use super::*;
use interprocess::local_socket::{prelude::*, GenericFilePath, ListenerOptions};
use std::io;
use yinz_ipc::ipc::{IpcReceiverWithContext, IpcSenderWithContext};

/// Bounds every read of a fixture. Call it before the first read: macOS refuses to set the limit
/// once the client has left.
fn limit_reads(receiver: &IpcReceiverWithContext<ClientToServerMsg>) {
    receiver
        .set_recv_timeout(Some(Duration::from_secs(30)))
        .unwrap();
}

#[test]
fn requests_are_correlated_and_a_lost_mutation_is_not_retried() {
    for mode in ["reply", "disconnect", "timeout"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cli.sock");
        let listener = ListenerOptions::new()
            .name(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
            .create_sync()
            .unwrap();
        let server = std::thread::spawn(move || {
            let mut sender =
                IpcSenderWithContext::<ServerToClientMsg>::new(listener.accept().unwrap());
            let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
            limit_reads(&receiver);
            assert!(matches!(
                receiver.recv_client_msg(),
                IpcRecv::Msg(ClientToServerMsg::DataRequest { .. }, _)
            ));
            if mode == "disconnect" {
                return;
            }
            if mode == "reply" {
                for id in ["another-request", "wanted"] {
                    sender
                        .send_server_msg(ServerToClientMsg::DataResponse {
                            request_id: id.into(),
                            result: Ok(serde_json::json!({"id":id}).to_string()),
                        })
                        .unwrap();
                }
            }
            assert!(
                matches!(
                    receiver.recv_client_msg(),
                    IpcRecv::Msg(ClientToServerMsg::ClientExited, _)
                ),
                "the only follow-up is disconnect, never another mutation"
            );
        });
        let result = exchange_at(
            &path,
            &SessionName::new("fixture"),
            // Only the missing reply should reach the deadline.
            match mode {
                "timeout" => Duration::from_millis(100),
                _ => Duration::from_secs(30),
            },
            ClientToServerMsg::DataRequest {
                request_id: "wanted".into(),
                request: yinz_types::cli::DataRequest::Apply {
                    namespace: "shared:test".into(),
                    mutations: vec![],
                },
            },
            |message| match message {
                ServerToClientMsg::DataResponse { request_id, result }
                    if request_id == "wanted" =>
                {
                    Some(Ok(serde_json::from_str::<serde_json::Value>(
                        &result.unwrap(),
                    )
                    .unwrap()))
                },
                _ => None,
            },
        );
        match mode {
            "reply" => assert_eq!(result.unwrap()["id"], "wanted"),
            "disconnect" => assert!(result.unwrap_err().to_string().contains("disconnected")),
            _ => assert!(result.unwrap_err().to_string().contains("not retried")),
        }
        server.join().unwrap();
    }
}

/// Call `pr.open` on a listener that answers the pipe with `replies` and then hangs up, or keeps
/// the connection open until the client leaves.
fn call(
    timeout: Duration,
    hang_up: bool,
    replies: impl FnOnce(String) -> Vec<ServerToClientMsg> + Send + 'static,
) -> Result<String, String> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cli.sock");
    let listener = ListenerOptions::new()
        .name(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
        .create_sync()
        .unwrap();
    let server = std::thread::spawn(move || {
        let mut sender = IpcSenderWithContext::<ServerToClientMsg>::new(listener.accept().unwrap());
        let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
        limit_reads(&receiver);
        let IpcRecv::Msg(
            ClientToServerMsg::Action {
                action:
                    Action::CliPipe {
                        pipe_id,
                        name,
                        payload,
                        plugin,
                        ..
                    },
                is_cli_client: true,
                ..
            },
            _,
        ) = receiver.recv_client_msg()
        else {
            panic!("expected one CLI pipe");
        };
        assert_eq!(name.as_deref(), Some("pr.open"));
        assert_eq!(payload.as_deref(), Some("{}"));
        assert_eq!(plugin.as_deref(), Some("plugin_7"));
        let mut answered = false;
        for reply in replies(pipe_id.clone()) {
            let answers = match &reply {
                ServerToClientMsg::CliPipeOutput { pipe_name, .. }
                | ServerToClientMsg::UnblockCliPipeInput { pipe_name } => *pipe_name == pipe_id,
                _ => false,
            };
            if let Err(error) = sender.send_server_msg(reply) {
                // The client leaves as soon as it has its answer. Only what follows the answer can
                // find it gone.
                let has_left = error.downcast_ref::<io::Error>().is_some_and(|error| {
                    matches!(
                        error.kind(),
                        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
                    )
                });
                assert!(answered && has_left, "{error:?}");
            }
            answered |= answers;
        }
        if !hang_up {
            assert!(
                matches!(
                    receiver.recv_client_msg(),
                    IpcRecv::Msg(ClientToServerMsg::ClientExited, _)
                ),
                "a call is never repeated"
            );
        }
    });
    let result = plugin_call_at(
        &path,
        &SessionName::new("fixture"),
        timeout,
        Action::CliPipe {
            focus_plugin: false,
            pipe_id: "wanted".into(),
            name: Some("pr.open".into()),
            payload: Some("{}".into()),
            plugin: Some("plugin_7".into()),
            args: None,
            configuration: None,
            launch_new: false,
            skip_cache: false,
            floating: None,
            in_place: None,
            cwd: None,
            pane_title: None,
        },
        None,
    )
    .map_err(|error| format!("{error:#}"));
    server.join().unwrap();
    result
}

#[test]
fn a_plugin_call_returns_its_own_text_or_says_what_is_known() {
    let long = Duration::from_secs(30);
    let output = |pipe_name: &str, output: &str| ServerToClientMsg::CliPipeOutput {
        pipe_name: pipe_name.into(),
        output: output.into(),
    };
    let unblock = |pipe_name: &str| ServerToClientMsg::UnblockCliPipeInput {
        pipe_name: pipe_name.into(),
    };
    assert_eq!(
        call(long, false, move |id| vec![
            output("other", "not mine"),
            unblock("other"),
            output(&id, "opened\n#7"),
            unblock(&id),
        ]),
        Ok("opened\n#7".into())
    );
    assert_eq!(
        call(long, false, move |id| vec![unblock(&id)]),
        Err("the command gave no reply".into())
    );
    for (reported, shown) in [
        ("failed: no such request", "failed: no such request"),
        (
            "stopped: gone; the outcome is unknown",
            "stopped: gone; the outcome is unknown",
        ),
        (
            "Plugin destination is invalid or missing: plugin_7",
            "stopped: Plugin destination is invalid or missing: plugin_7; the outcome is unknown",
        ),
    ] {
        assert_eq!(
            call(long, false, move |_| vec![ServerToClientMsg::LogError {
                lines: vec![reported.into()]
            }]),
            Err(shown.into())
        );
    }
    let lost = call(long, true, |_| vec![]).unwrap_err();
    assert!(
        lost.contains("lost the connection") && lost.ends_with("the outcome is unknown"),
        "{lost}"
    );
    let late = call(Duration::from_millis(100), false, |_| vec![]).unwrap_err();
    assert_eq!(late, "no reply within 0.1 seconds; the outcome is unknown");
}

/// Sends `operation` to a session that reads it and never answers, as one that cannot decode it.
fn unanswered(operation: yinz_types::cli::PluginOperation) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cli.sock");
    let listener = ListenerOptions::new()
        .name(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
        .create_sync()
        .unwrap();
    let server = std::thread::spawn(move || {
        let sender = IpcSenderWithContext::<ServerToClientMsg>::new(listener.accept().unwrap());
        let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
        limit_reads(&receiver);
        assert!(matches!(
            receiver.recv_client_msg(),
            IpcRecv::Msg(ClientToServerMsg::PluginRequest { request, .. }, _)
                if request.operation == operation
        ));
        assert!(
            matches!(
                receiver.recv_client_msg(),
                IpcRecv::Msg(ClientToServerMsg::ClientExited, _)
            ),
            "the request is not repeated"
        );
    });
    let error = plugin_request_at(
        &path,
        &SessionName::new("fixture"),
        Duration::from_millis(100),
        yinz_types::cli::PluginRequest {
            operation,
            target: None,
            configuration: None,
            fallback: None,
            candidates: vec![],
            caller: None,
        },
    )
    .unwrap_err();
    server.join().unwrap();
    format!("{error:#}")
}

#[test]
fn plugin_keys_without_a_reply_say_that_the_session_may_be_older() {
    use yinz_types::cli::PluginOperation;
    assert_eq!(
        unanswered(PluginOperation::Keys),
        "no reply from session fixture within 0.1 seconds; the session may be older than this command and may need an update"
    );
    let list = unanswered(PluginOperation::List);
    assert!(list.contains("check required background plugins"), "{list}");
}
