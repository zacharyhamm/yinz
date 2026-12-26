use super::*;
use yinz_runtime::channels::{unbounded, SenderWithContext};

fn write_barrier(
    started: std::sync::mpsc::Sender<()>,
    released: std::sync::mpsc::Receiver<()>,
) -> Box<dyn Fn() + Send + Sync> {
    let released = Mutex::new(Some(released));
    Box::new(move || {
        // Catch-up writes must not consume another release during shutdown.
        if let Some(released) = released.lock().unwrap().take() {
            started.send(()).unwrap();
            released.recv_timeout(Duration::from_secs(10)).unwrap();
        }
    })
}

#[test]
fn checkpoint_write_barrier_only_blocks_the_first_write() {
    let (started, received) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let barrier = write_barrier(started, released);
    release.send(()).unwrap();
    barrier();
    received.try_recv().unwrap();
    barrier();
    assert!(received.try_recv().is_err());
}

#[test]
fn checkpoint_task_finishes_before_background_thread_on_exit_and_receive_error() {
    for disconnect in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (started, received) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let (jobs, receiver) = unbounded();
        let jobs = SenderWithContext::new(jobs);
        let mut bus = Bus::new(vec![receiver], None, None, None, None, None, None, None);
        bus.senders.sink_missing();
        bus.senders.session_checkpoint = Arc::new(SessionCheckpointWriter {
            cache_dir: Some(root.path().to_owned()),
            name: Mutex::new(None),
            closed: AtomicBool::new(false),
            progress: Mutex::default(),
            before_write: Some(write_barrier(started, released)),
            after_abort: None,
        });
        let worker = std::thread::spawn(move || background_jobs_main(bus, None, false));
        jobs.send(BackgroundJob::ReportSessionInfo(
            "owned".into(),
            SessionInfo::default(),
        ))
        .unwrap();
        received.recv_timeout(Duration::from_secs(10)).unwrap();
        if !disconnect {
            jobs.send(BackgroundJob::Exit).unwrap();
        }
        drop(jobs);
        let (finished, completion) = std::sync::mpsc::channel();
        let joiner = std::thread::spawn(move || finished.send(worker.join().unwrap()).unwrap());
        // The checkpoint is inside a synchronous write. Shutdown cannot finish until
        // it is released, even though the async task has received cancellation.
        assert!(matches!(
            completion.recv_timeout(Duration::from_millis(100)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        release.send(()).unwrap();
        // The released write still syncs four times; under a loaded disk that alone has
        // taken five seconds. What is under test is the order, not the latency.
        assert_eq!(
            completion
                .recv_timeout(yinz_test_support::default_timeout())
                .unwrap()
                .is_err(),
            disconnect
        );
        joiner.join().unwrap();
        assert!(root.path().join("owned/current").exists());
        fs::remove_dir_all(root.path().join("owned")).unwrap();
        assert!(!root.path().join("owned").exists());
    }
}

#[test]
fn checkpoint_shutdown_does_not_start_overdue_writes_after_cancellation() {
    let root = tempfile::tempdir().unwrap();
    let (started, received) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let (aborted, abort_received) = std::sync::mpsc::channel();
    let (jobs, receiver) = unbounded();
    let jobs = SenderWithContext::new(jobs);
    let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = writes.clone();
    let released = Mutex::new(Some(released));
    let mut bus = Bus::new(vec![receiver], None, None, None, None, None, None, None);
    bus.senders.sink_missing();
    bus.senders.session_checkpoint = Arc::new(SessionCheckpointWriter {
        cache_dir: Some(root.path().to_owned()),
        name: Mutex::new(None),
        closed: AtomicBool::new(false),
        progress: Mutex::default(),
        before_write: Some(Box::new(move || {
            observed.fetch_add(1, Ordering::SeqCst);
            if let Some(released) = released.lock().unwrap().take() {
                started.send(()).unwrap();
                released.recv_timeout(Duration::from_secs(10)).unwrap();
            }
        })),
        after_abort: Some(Box::new(move || aborted.send(()).unwrap())),
    });
    let (finished, completion) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        finished
            .send(background_jobs_main(bus, None, false))
            .unwrap();
    });
    jobs.send(BackgroundJob::ReportSessionInfo(
        "owned".into(),
        SessionInfo::default(),
    ))
    .unwrap();
    received.recv_timeout(Duration::from_secs(10)).unwrap();
    jobs.send(BackgroundJob::Exit).unwrap();
    abort_received.recv_timeout(Duration::from_secs(5)).unwrap();
    // Make the next interval overdue while cancellation waits for this write.
    assert!(matches!(
        received.recv_timeout(Duration::from_millis(
            SESSION_METADATA_WRITE_INTERVAL_MS + 100
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));
    release.send(()).unwrap();
    // As above: the released write syncs, so give it the shared deadline.
    completion
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
        .unwrap();
    worker.join().unwrap();
    assert_eq!(
        writes.load(Ordering::SeqCst),
        1,
        "shutdown started an unnecessary catch-up checkpoint"
    );
    assert!(root.path().join("owned/current").exists());
}

/// A rename polls for the writer, so writes on a slow disk must leave it a chance.
#[test]
fn a_checkpoint_that_outlasts_the_interval_is_followed_by_a_pause() {
    let root = tempfile::tempdir().unwrap();
    let interval = Duration::from_millis(SESSION_METADATA_WRITE_INTERVAL_MS);
    let (started, received) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let (jobs, receiver) = unbounded();
    let jobs = SenderWithContext::new(jobs);
    let released = Mutex::new(Some(released));
    let mut bus = Bus::new(vec![receiver], None, None, None, None, None, None, None);
    bus.senders.sink_missing();
    bus.senders.session_checkpoint = Arc::new(SessionCheckpointWriter {
        cache_dir: Some(root.path().to_owned()),
        name: Mutex::new(None),
        closed: AtomicBool::new(false),
        progress: Mutex::default(),
        before_write: Some(Box::new(move || {
            let _ = started.send(Instant::now());
            if let Some(released) = released.lock().unwrap().take() {
                released.recv_timeout(Duration::from_secs(10)).unwrap();
            }
        })),
        after_abort: None,
    });
    let worker = std::thread::spawn(move || background_jobs_main(bus, None, false));
    jobs.send(BackgroundJob::ReportSessionInfo(
        "slow".into(),
        SessionInfo::default(),
    ))
    .unwrap();
    received.recv_timeout(Duration::from_secs(10)).unwrap();
    // Hold the write until the next one is overdue.
    assert!(received
        .recv_timeout(interval + Duration::from_millis(100))
        .is_err());
    let finished = Instant::now();
    release.send(()).unwrap();
    let next = received
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap();
    // Load can only make this longer. Tokio's timer rounds to milliseconds.
    assert!(
        next - finished >= interval - Duration::from_millis(2),
        "the next checkpoint began {:?} after a slow one",
        next - finished
    );
    jobs.send(BackgroundJob::Exit).unwrap();
    worker.join().unwrap().unwrap();
}

/// Render passes, time limits and sockets of a session all run on this runtime, and any of its
/// workers can be the one that serves them. With a single worker that is certain.
#[test]
fn a_checkpoint_that_is_being_written_holds_up_neither_rendering_nor_time_limits() {
    // Far more than a pass takes, and short enough that a failure is reported before the test
    // runner gives up.
    let ample = Duration::from_secs(30);
    let root = tempfile::tempdir().unwrap();
    let runtime = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap(),
    );
    let (started, writing) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Mutex::new(released);
    let (jobs, receiver) = unbounded();
    let jobs = SenderWithContext::new(jobs);
    let (screen, screen_receiver) = unbounded();
    let mut bus = Bus::new(
        vec![receiver],
        Some(&SenderWithContext::new(screen)),
        None,
        None,
        None,
        None,
        None,
        None,
    );
    bus.senders.sink_missing();
    bus.senders.session_checkpoint = Arc::new(SessionCheckpointWriter {
        cache_dir: Some(root.path().to_owned()),
        name: Mutex::new(None),
        closed: AtomicBool::new(false),
        progress: Mutex::default(),
        // A disk that does not answer until the test has looked.
        before_write: Some(Box::new(move || {
            let _ = started.send(());
            let _ = released.lock().unwrap().recv();
        })),
        after_abort: None,
    });
    let worker = std::thread::spawn({
        let runtime = runtime.clone();
        move || background_jobs_with_runtime(bus, None, false, &runtime)
    });
    jobs.send(BackgroundJob::ReportSessionInfo(
        "slow-disk".into(),
        SessionInfo::default(),
    ))
    .unwrap();
    writing
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap();

    jobs.send(BackgroundJob::RenderToClients).unwrap();
    let rendered = matches!(
        screen_receiver.recv_timeout(ample),
        Ok((ScreenInstruction::RenderToClients, _))
    );
    let (expired, limit) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        runtime.block_on(async {
            let forever = std::future::pending::<()>();
            let _ = tokio::time::timeout(Duration::from_millis(10), forever).await;
        });
        let _ = expired.send(());
    });
    // One full wait is enough to show the defect.
    let limited = rendered && limit.recv_timeout(ample).is_ok();

    drop(release);
    waiter.join().unwrap();
    jobs.send(BackgroundJob::Exit).unwrap();
    worker.join().unwrap().unwrap();
    assert!(
        rendered,
        "no render pass while a checkpoint was being written"
    );
    assert!(
        limited,
        "a time limit did not end while a checkpoint was being written"
    );
}
