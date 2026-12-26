use super::*;
use crate::completion::{ACTION_COMPLETION_TIMEOUT, CLI_SAVE_TIMEOUT};
use crossbeam::channel::{unbounded, RecvTimeoutError};
use std::time::Duration;
use yinz_runtime::channels::SenderWithContext;

#[test]
fn reconfiguration_waits_for_server_completion_past_the_action_timeout() {
    for write_to_disk in [false, true] {
        let (server_tx, server_rx) = unbounded();
        let (result_tx, result_rx) = unbounded();
        let route = std::thread::spawn(move || {
            let result = route_action(
                Action::Reconfigure {
                    config: "mouse_mode false".into(),
                    write_to_disk,
                },
                ClientId::new(1),
                None,
                None,
                ThreadSenders {
                    to_server: Some(SenderWithContext::new(server_tx)),
                    ..Default::default()
                }
                .or_sink(),
                None,
                None,
                None,
                false,
                ActionCaller::Plugin,
            )
            .unwrap()
            .1
            .unwrap();
            result_tx.send(result).unwrap();
        });
        let ServerInstruction::ReconfigureAllClients {
            completion: Some(mut completion),
            ..
        } = server_rx.recv_timeout(Duration::from_secs(10)).unwrap().0
        else {
            panic!("expected a reconfiguration request");
        };
        // Hold the server's acknowledgement beyond the deadline that used to report success.
        assert!(matches!(
            result_rx.recv_timeout(ACTION_COMPLETION_TIMEOUT + Duration::from_millis(500)),
            Err(RecvTimeoutError::Timeout)
        ));
        if write_to_disk {
            completion.set_exit_status(1);
            completion.set_error_message("write failed".into());
        }
        drop(completion);
        let result = result_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(result.confirmed);
        assert_eq!(result.exit_status, write_to_disk.then_some(1));
        assert_eq!(
            result.error_message.as_deref(),
            write_to_disk.then_some("write failed")
        );
        route.join().unwrap();
    }
}

#[test]
fn cli_saves_wait_for_the_disk_and_never_report_an_unconfirmed_save() {
    enum Answer {
        Slow,
        Dropped,
    }
    for answer in [Answer::Slow, Answer::Dropped] {
        let (screen_tx, screen_rx) = unbounded();
        let (result_tx, result_rx) = unbounded();
        let route = std::thread::spawn(move || {
            let result = route_action(
                Action::SaveSession,
                ClientId::new(1),
                Some(ClientId::new(2)),
                None,
                ThreadSenders {
                    to_screen: Some(SenderWithContext::new(screen_tx)),
                    ..Default::default()
                }
                .or_sink(),
                None,
                None,
                None,
                false,
                ActionCaller::Cli,
            )
            .unwrap()
            .1
            .unwrap();
            result_tx.send(result).unwrap();
        });
        let ScreenInstruction::SaveSession(_, Some(mut completion)) =
            screen_rx.recv_timeout(Duration::from_secs(10)).unwrap().0
        else {
            panic!("expected a save with a completion");
        };
        let finish = CLI_SAVE_TIMEOUT + Duration::from_secs(10);
        let error = match answer {
            Answer::Slow => {
                // A disk sync outlasting the ordinary action timeout used to read as saved.
                assert!(matches!(
                    result_rx.recv_timeout(ACTION_COMPLETION_TIMEOUT + Duration::from_millis(500)),
                    Err(RecvTimeoutError::Timeout)
                ));
                completion.confirm();
                drop(completion);
                result_rx.recv_timeout(finish).unwrap().error_message
            },
            Answer::Dropped => {
                drop(completion);
                result_rx.recv_timeout(finish).unwrap().error_message
            },
        };
        match answer {
            Answer::Slow => assert_eq!(error, None),
            Answer::Dropped => assert_eq!(error.as_deref(), Some(SAVE_ENDED_EARLY)),
        }
        route.join().unwrap();
    }

    // Never answered.
    let (completion, receiver) = tokio::sync::oneshot::channel();
    let result = wait_for_session_save(
        receiver,
        "save",
        Duration::from_millis(50),
        &Default::default(),
    );
    assert!(!result.confirmed);
    assert!(result
        .error_message
        .unwrap()
        .contains("not confirmed in time"));
    drop(completion);
}

/// A rename that waits for a checkpoint fails after three seconds. Giving up on it after one
/// used to read as renamed.
#[test]
fn a_cli_rename_waits_for_its_outcome_past_the_action_timeout() {
    let (screen_tx, screen_rx) = unbounded();
    let (result_tx, result_rx) = unbounded();
    let route = std::thread::spawn(move || {
        let result = route_action(
            Action::RenameSession {
                name: "renamed".into(),
            },
            ClientId::new(1),
            Some(ClientId::new(2)),
            None,
            ThreadSenders {
                to_screen: Some(SenderWithContext::new(screen_tx)),
                ..Default::default()
            }
            .or_sink(),
            None,
            None,
            None,
            false,
            ActionCaller::Cli,
        )
        .unwrap()
        .1
        .unwrap();
        result_tx.send(result).unwrap();
    });
    let ScreenInstruction::RenameSession(_, _, Some(mut completion)) =
        screen_rx.recv_timeout(Duration::from_secs(10)).unwrap().0
    else {
        panic!("expected a rename with a completion");
    };
    assert!(matches!(
        result_rx.recv_timeout(ACTION_COMPLETION_TIMEOUT + Duration::from_millis(500)),
        Err(RecvTimeoutError::Timeout)
    ));
    completion.set_exit_status(1);
    completion.set_error_message("the session is still being saved".into());
    drop(completion);
    let result = result_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(result.exit_status, Some(1));
    assert_eq!(
        result.error_message.as_deref(),
        Some("the session is still being saved")
    );
    route.join().unwrap();
}
