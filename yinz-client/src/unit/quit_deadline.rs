use super::*;

const NEVER: Duration = Duration::from_secs(60 * 60);

#[test]
fn an_unanswered_quit_signal_expires() {
    let (signals, received) = mpsc::channel();
    signals.send(()).unwrap();
    assert!(expires(&received, Duration::from_millis(1), NEVER));
}

#[test]
fn a_repeated_quit_signal_does_not_wait_for_the_limit() {
    let (signals, received) = mpsc::channel();
    signals.send(()).unwrap();
    signals.send(()).unwrap();
    assert!(expires(&received, NEVER, Duration::ZERO));
}

/// A closing terminal window often delivers SIGHUP twice.
#[test]
fn a_doubled_hangup_leaves_time_for_an_orderly_exit() {
    let (signals, received) = mpsc::channel();
    signals.send(()).unwrap();
    signals.send(()).unwrap();
    drop(signals);
    assert!(!expires(&received, NEVER, NEVER));
}

#[test]
fn a_client_that_ends_without_a_signal_ends_the_wait() {
    let (signals, received) = mpsc::channel();
    drop(signals);
    assert!(!expires(&received, Duration::ZERO, Duration::ZERO));
}

#[test]
fn only_the_first_signal_is_sent_to_the_server_and_an_ended_client_is_left_alone() {
    let (left, leaving) = mpsc::channel();
    let deadline = QuitDeadline::spawn(move || left.send(()).unwrap()).unwrap();
    assert!(deadline.signal());
    assert!(!deadline.signal());
    deadline.finish();
    drop(deadline);
    assert_eq!(
        leaving.recv_timeout(yinz_test_support::default_timeout()),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}
