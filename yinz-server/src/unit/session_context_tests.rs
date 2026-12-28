//! Session init resolves one runtime context and hands that same value to the server OS, the
//! session's own senders and every worker bus.

use super::session_shutdown_tests::{SpawnFailure, SPAWN_FAILURE};
use super::*;

struct WorkerBus {
    name: &'static str,
    context: Option<Arc<RuntimeContext>>,
    screen_bounded: Option<bool>,
    plugin_bounded: Option<bool>,
}

thread_local! {
    static WORKER_BUSES: std::cell::RefCell<Vec<WorkerBus>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Called by `init_session` with each worker bus's senders, just before the worker spawns.
pub(super) fn record_worker_bus(name: &'static str, senders: &ThreadSenders) {
    WORKER_BUSES.with(|buses| {
        buses.borrow_mut().push(WorkerBus {
            name,
            context: senders.context.clone(),
            plugin_bounded: senders
                .to_plugin
                .as_ref()
                .map(SenderWithContext::is_bounded),
            screen_bounded: senders
                .to_screen
                .as_ref()
                .map(SenderWithContext::is_bounded),
        })
    });
}

#[test]
fn every_worker_bus_carries_the_one_session_context() {
    const WORKERS: [&str; 5] = ["pty", "screen", "plugins", "pty_writer", "background_jobs"];
    let temp = tempfile::tempdir().unwrap();
    let data_dir = temp.path().join("data");
    let shutdown = Shutdown::default();
    // A full server queue, as in the worker-spawn failure tests: the stand-in workers assert
    // that they cannot deliver, so nothing reaches a server loop that does not exist.
    let (to_server, server_receiver) = channels::bounded(1);
    let to_server = shutdown.sender(to_server);
    to_server.send(ServerInstruction::KillSession).unwrap();
    let os = crate::capturing_os::CapturingOs::default();
    let os_context = os.runtime_context.clone();
    let completed = yinz_test_support::Watched::new(Vec::new());
    let worker_completed = completed.clone();
    let socket_root = temp.path().to_path_buf();
    let session_data_dir = data_dir.clone();
    let (result_tx, result_rx) = channels::bounded(1);
    let initializer = thread::spawn(move || {
        WORKER_BUSES.with(|buses| buses.borrow_mut().clear());
        // The last worker fails to spawn, so init stops after every bus has been built.
        SPAWN_FAILURE.with(|injection| {
            injection.replace(Some(SpawnFailure {
                name: "background_jobs",
                to_server: to_server.clone(),
                completed: worker_completed,
            }));
        });
        let ownership = Arc::new(
            yinz_ipc::session_ownership::SessionOwnership::acquire_for_startup(
                &socket_root.join("session"),
            )
            .unwrap()
            .unwrap(),
        );
        let mut starting = None;
        let result = init_session(
            Arc::new(
                RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(&socket_root)).unwrap(),
            ),
            None,
            &mut starting,
            Box::new(os),
            to_server,
            shutdown,
            ownership,
            envs::SessionState::new("session-context".into()),
            Arc::new(background_jobs::SessionCheckpointWriter::default()),
            ClientAttributes::default(),
            Options {
                host_id: Some(yinz_types::internal_ids::HostId::new("configured-host")),
                ..Options::default()
            },
            Layout::default(),
            CliAssets {
                data_dir: Some(session_data_dir),
                ..Default::default()
            },
            Config::default(),
            None,
            ClientId::new(1),
        );
        SPAWN_FAILURE.with(|injection| injection.take());
        let buses = WORKER_BUSES.with(|buses| buses.take());
        let session_context = starting
            .as_ref()
            .and_then(|session: &SessionMetaData| session.senders.context.clone());
        result_tx
            .send((buses, session_context, result.unwrap_err()))
            .unwrap();
        drop(starting);
    });
    let (buses, session_context, error) = result_rx
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap();
    drop(server_receiver);
    initializer.join().unwrap();
    assert!(
        format!("{error:#}").contains("start background_jobs thread"),
        "{error:#}"
    );

    let context = session_context.expect("the session's senders carry the context");
    assert_eq!(context.host_id().as_str(), "configured-host");
    assert_eq!(context.paths().data_dir(), data_dir);
    let os_context = os_context
        .lock()
        .clone()
        .expect("the server OS was given the context");
    assert!(Arc::ptr_eq(&os_context, &context));
    assert_eq!(
        buses.iter().map(|bus| bus.name).collect::<Vec<_>>(),
        WORKERS,
        "every worker's bus is recorded"
    );
    for WorkerBus {
        name,
        context: bus_context,
        screen_bounded,
        plugin_bounded,
    } in buses
    {
        // A plugin can queue more plugin work while handling a request.
        // Omitting its own sender silently loses that work.
        if name == "plugins" {
            assert_eq!(
                plugin_bounded,
                Some(false),
                "plugins need a nonblocking route to themselves"
            );
        } else {
            assert!(
                plugin_bounded.is_some(),
                "{name} cannot reach the plugin thread"
            );
        }
        // Streaming producers must slow down if the screen falls behind.
        // The screen itself must be able to enqueue work without waiting on itself.
        match name {
            "pty" | "plugins" => assert_eq!(screen_bounded, Some(true), "{name} floods the screen"),
            "screen" => assert_eq!(
                screen_bounded,
                Some(false),
                "screen can block on its own queue"
            ),
            _ => {},
        }
        let bus_context = bus_context.unwrap_or_else(|| panic!("the {name} bus has no context"));
        assert!(
            Arc::ptr_eq(&bus_context, &context),
            "the {name} bus has another context"
        );
    }
    assert_eq!(
        completed.lock().len(),
        WORKERS.len() - 1,
        "every started worker joined"
    );
}
