use super::*;

#[test]
fn a_disconnected_pipe_owner_can_be_removed_during_delivery() {
    let state = Arc::new(RwLock::new(SessionState::new()));
    let session = Arc::new(RwLock::new(None));
    let (owner, other) = {
        let mut state = state.write().unwrap();
        let owner = state.new_client().unwrap();
        let other = state.new_client().unwrap();
        state.associate_pipe_with_client("owned".into(), owner);
        state.associate_pipe_with_client("other".into(), other);
        (owner, other)
    };
    let capture = crate::capturing_os::CapturingOs {
        fail_client: Some(owner),
        ..Default::default()
    };
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());
    send_to_cli_pipe(
        "owned".into(),
        |pipe_name| {
            // Catch a guard held across the send without waiting for a deadlock.
            assert!(state.try_write().is_ok());
            ServerToClientMsg::UnblockCliPipeInput { pipe_name }
        },
        &mut os,
        &state,
        &session,
    )
    .unwrap();
    assert_eq!(state.read().unwrap().get_pipe("owned"), None);
    assert_eq!(state.read().unwrap().get_pipe("other"), Some(other));
    send_to_cli_pipe(
        "owned".into(),
        |_| panic!("a late reply to a departed client must be discarded"),
        &mut os,
        &state,
        &session,
    )
    .unwrap();
    assert!(capture.server_to_client_messages.lock().is_empty());
}

#[test]
fn pipe_output_that_fits_in_a_frame_reaches_the_cli_unchanged() {
    assert_eq!(
        cli_pipe_reply("pipe".into(), "{\"ok\":true}\n".into()),
        ServerToClientMsg::CliPipeOutput {
            pipe_name: "pipe".into(),
            output: "{\"ok\":true}\n".into(),
        }
    );
}

/// The thread writing to the client refuses a frame over the limit but can only log it, so
/// before the server checked, `yinz pipe` took the plugin's unblock that followed and exited 0
/// with an empty stdout, and `yinz agent store` waited out its deadline.
#[test]
fn pipe_output_too_large_for_a_frame_reaches_the_cli_as_an_error() {
    let reply = cli_pipe_reply("pipe".into(), "x".repeat(yinz_ipc::MAX_IPC_FRAME_LEN));
    // The variant's name, never `{reply:?}`, which would print 64 MiB.
    let ServerToClientMsg::LogError { lines } = reply else {
        panic!("expected LogError, got {}", <&'static str>::from(&reply));
    };
    let error = lines.concat();
    assert!(
        error.contains(&yinz_ipc::MAX_IPC_FRAME_LEN.to_string()),
        "{error}"
    );
}
