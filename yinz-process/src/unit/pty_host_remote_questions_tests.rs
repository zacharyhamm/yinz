use super::*;
use crate::pty_host::tests::wait_until;
use yinz_types::input::command::RunCommand;

/// The two ends that `serve` and its endpoint have, with a wait of `retry` after a failure.
fn stop_pair(retry: Duration) -> (UnixStream, UnixStream) {
    let (stop, stopped) = UnixStream::pair().unwrap();
    stopped.set_read_timeout(Some(retry)).unwrap();
    (stop, stopped)
}

#[test]
fn a_question_endpoint_serves_again_after_failures_that_pass() {
    let (_stop, stopped) = stop_pair(RETRY_WAIT);
    let (client, _peer) = UnixStream::pair().unwrap();
    // `poll` fails with the first and `accept` with the others.
    let mut results = [Errno::ENOMEM, Errno::EMFILE, Errno::ECONNABORTED]
        .map(|errno| Err(errno.into()))
        .into_iter()
        .chain([Ok(Some(client)), Ok(None)]);
    let mut answered = 0;
    let start = std::time::Instant::now();
    serve(
        &stopped,
        || results.next().unwrap(),
        |_| {
            answered += 1;
            true
        },
    );
    assert_eq!(answered, 1);
    assert!(start.elapsed() >= RETRY_WAIT * 3, "it did not wait");
}

#[test]
fn dropping_a_question_endpoint_ends_its_wait_after_a_failure() {
    let (stop, stopped) = stop_pair(Duration::from_secs(3600));
    let (failed, failures) = mpsc::channel();
    let server = std::thread::spawn(move || {
        serve(
            &stopped,
            || {
                failed.send(()).unwrap();
                Err(Errno::ENOMEM.into())
            },
            |_| true,
        );
    });
    failures.recv().unwrap();
    drop(stop);
    wait_until(|| server.is_finished(), "the endpoint's thread to end");
    assert_eq!(failures.try_iter().count(), 0, "it tried again");
}

#[test]
fn a_question_endpoint_whose_thread_ended_is_replaced() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let (ours, _theirs) = UnixStream::pair().unwrap();
    let conn = Arc::new(
        RemoteConn::new(
            ours,
            "build-box".to_owned(),
            "tok".to_owned(),
            RunCommand::default(),
            None,
        )
        .unwrap(),
    );
    // Its thread ends with the first client, because it has no connection to ask.
    let ended = Endpoint::bind(dir.path(), Weak::new()).unwrap();
    let (reference, path) = (ended.reference.clone(), ended.socket.0.clone());
    let mut questions = OfferedQuestions {
        current: true,
        endpoint: Some(ended),
        ..Default::default()
    };
    let mut lookup = || questions.endpoint(dir.path(), &conn).unwrap().unwrap();
    assert_eq!(lookup(), reference);
    drop(UnixStream::connect(&path).unwrap());
    wait_until(|| !path.exists(), "the socket to be removed");
    let replacement = lookup();
    assert_ne!(replacement, reference);
    UnixStream::connect(endpoint_path(dir.path(), &replacement)).unwrap();
}
