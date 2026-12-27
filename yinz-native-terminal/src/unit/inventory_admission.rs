use super::*;
use std::sync::{atomic::AtomicUsize, mpsc};
use yinz_test_support::default_timeout;

#[test]
fn native_session_inventory_shutdown_rejects_worker_resuming_at_ssh_admission() {
    let shutdown = Shutdown::default();
    let cancelled = shutdown.generation().unwrap();
    let launches = AtomicUsize::new(0);
    let (entered, at_admission) = mpsc::channel();
    let (resume, gate) = mpsc::channel();
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let gate = gate;
            entered.send(()).unwrap();
            gate.recv_timeout(default_timeout()).unwrap();
            shutdown.run_ssh(&cancelled, || Ok(launches.fetch_add(1, Ordering::Relaxed)))
        });
        at_admission.recv_timeout(default_timeout()).unwrap();
        shutdown.drain(false);
        resume.send(()).unwrap();
        assert_eq!(
            worker.join().unwrap().unwrap_err().to_string(),
            "Inventory cancelled"
        );
        assert_eq!(launches.load(Ordering::Relaxed), 0);
        // Sealing is independently sufficient even without a cancelled generation.
        assert!(shutdown
            .run_ssh(&AtomicBool::new(false), || Ok(()))
            .is_err());
    });
}

#[test]
fn native_session_inventory_shutdown_waits_for_admitted_query_before_child_launch() {
    let shutdown = Shutdown::default();
    let cancelled = shutdown.generation().unwrap();
    let finished = AtomicBool::new(false);
    let (entered, admitted) = mpsc::channel();
    let (resume, gate) = mpsc::channel();
    let (waiting, at_fence) = mpsc::channel();
    lock(&shutdown.state).waiting_for_queries = Some(waiting);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let gate = gate;
            shutdown
                .run_ssh(&cancelled, || {
                    entered.send(()).unwrap();
                    gate.recv_timeout(default_timeout()).unwrap();
                    assert!(cancelled.load(Ordering::Acquire));
                    finished.store(true, Ordering::Release);
                    Ok(())
                })
                .unwrap();
        });
        admitted.recv_timeout(default_timeout()).unwrap();
        let drain = scope.spawn(|| {
            shutdown.drain(false);
            assert!(finished.load(Ordering::Acquire));
        });
        // The predicate runs with the admission mutex held. The query can only
        // release its guard once drain enters the condvar wait.
        at_fence.recv_timeout(default_timeout()).unwrap();
        assert!(!drain.is_finished());
        resume.send(()).unwrap();
        drain.join().unwrap();
    });
}
