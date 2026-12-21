//! Bookkeeping around plugins that are still *loading* - in `loading_plugins`, not yet in the
//! `PluginMap`. These are the states no end-to-end test can observe: whether a cancellation mark
//! was left for a loader that will run, or for one that already gave up.

use super::*;
use crate::plugin_panes::ShowPane;
use crate::reply_verifier as rv;
use yinz_bus::screen::AddPluginRequest;
use yinz_types::data::CommandType as Cmd;

/// A pane load as `PluginInstruction::Load` asks for one: a declared plugin floats, an
/// undeclared one runs headless.
fn shown() -> PaneRequest {
    PaneRequest::Show(Box::new(ShowPane {
        should_float: Some(true),
        in_place: false,
        replaced: yinz_bus::pty::ReplacedPane::Suppress,
        run: RunPluginOrAlias::RunPlugin(RunPlugin::default()),
        title: None,
        tab: None,
        pane_id_to_replace: None,
        cwd: None,
        coordinates: None,
        should_focus: None,
        client_id: None,
        completion: None,
        overlay: None,
        owned_tooltip: false,
        reserved_slot: None,
    }))
}

use notify_debouncer_full::notify::RecommendedWatcher;
use std::collections::BTreeMap;
use tempfile::tempdir;
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_types::data::PluginTag;

#[path = "plugin_loader_tests.rs"]
mod loader_tests;

#[test]
fn update_readiness_waits_for_queued_loads_and_reports_failure_to_every_waiter() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(400);
    test.bridge
        .loading_plugins
        .insert((plugin, RunPlugin::default()));
    let (reply, receiver) = std::sync::mpsc::channel();
    let mut readiness =
        crate::update_quiescence::Readiness::new("operation".into(), &test.bridge, reply);
    let (duplicate, repeated) = std::sync::mpsc::channel();
    readiness.add_reply(duplicate);
    assert!(!readiness.poll(&test.bridge));
    assert!(receiver.try_recv().is_err());
    // A dependent load started by the first plugin must also settle.
    let dependent = PluginId::new(401);
    test.bridge
        .loading_plugins
        .insert((dependent, RunPlugin::default()));
    test.bridge.loading_plugins.retain(|(id, _)| *id != plugin);
    assert!(!readiness.poll(&test.bridge));
    test.bridge.loading_plugins.clear();
    test.bridge
        .latest_plugin_errors
        .insert(dependent, "startup failed".into());
    assert!(readiness.poll(&test.bridge));
    for receiver in [receiver, repeated] {
        assert!(receiver
            .recv_timeout(rv::default_timeout())
            .unwrap()
            .unwrap_err()
            .contains("startup failed"));
    }
}

#[test]
fn update_readiness_acknowledges_success_without_waiting_for_recurring_jobs() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(402);
    test.bridge
        .loading_plugins
        .insert((plugin, RunPlugin::default()));
    let (reply, receiver) = std::sync::mpsc::channel();
    let mut readiness =
        crate::update_quiescence::Readiness::new("operation".into(), &test.bridge, reply);
    assert!(!readiness.poll(&test.bridge));
    test.bridge.loading_plugins.clear();
    assert!(readiness.poll(&test.bridge));
    assert_eq!(
        receiver.recv_timeout(rv::default_timeout()).unwrap(),
        Ok(())
    );
}

#[test]
fn update_readiness_retry_retains_permission_obligation_then_accepts_repaired_load() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(403);
    test.bridge
        .loading_plugins
        .insert((plugin, RunPlugin::default()));
    test.bridge
        .plugin_ids_waiting_for_permission_request
        .insert(plugin);
    for _ in 0..2 {
        let (reply, receiver) = std::sync::mpsc::channel();
        let mut readiness =
            crate::update_quiescence::Readiness::new("operation".into(), &test.bridge, reply);
        assert!(
            readiness.poll(&test.bridge),
            "permission repair must not wait for the load it blocks"
        );
        assert!(receiver
            .recv_timeout(rv::default_timeout())
            .unwrap()
            .unwrap_err()
            .contains("requires permissions"));
        // A later Finish must still see this pending request even after the
        // loader has changed state while the user repairs the destination.
        test.bridge.loading_plugins.clear();
    }
    test.bridge
        .plugin_ids_waiting_for_permission_request
        .remove(&plugin);
    test.bridge
        .loading_plugins
        .insert((plugin, RunPlugin::default()));
    let (reply, receiver) = std::sync::mpsc::channel();
    let mut readiness =
        crate::update_quiescence::Readiness::new("operation".into(), &test.bridge, reply);
    assert!(!readiness.poll(&test.bridge));
    test.bridge.loading_plugins.clear();
    assert!(readiness.poll(&test.bridge));
    assert_eq!(
        receiver.recv_timeout(rv::default_timeout()).unwrap(),
        Ok(())
    );
}

thread_local! {
    pub(super) static FAIL_AGENT_PROJECT_SPAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[test]
fn project_resolver_spawn_failure_replies_for_every_requested_project() {
    let test = TestBridge::new();
    FAIL_AGENT_PROJECT_SPAWN.set(true);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        test.bridge.resolve_agent_event_projects(
            17,
            vec![],
            vec!["one".to_owned(), "two".to_owned()],
        );
    }));
    FAIL_AGENT_PROJECT_SPAWN.set(false);
    result.expect("thread creation failure must not panic the plugin host");

    let receiver = test.receiver::<ScreenInstruction>();
    let ScreenInstruction::AgentEventProjects(version, projects) =
        receiver.recv_timeout(rv::default_timeout()).unwrap().0
    else {
        panic!("missing project resolution response");
    };
    assert_eq!(version, 17);
    assert_eq!(
        projects.keys().map(String::as_str).collect::<Vec<_>>(),
        ["one", "two"]
    );
    assert!(projects.values().all(|result| result
        .as_ref()
        .unwrap_err()
        .contains("start agent project resolver")));
    assert!(
        receiver.try_recv().is_err(),
        "one completion per resolution"
    );

    test.bridge.resolve_agent_event_projects(18, vec![], vec![]);
    assert!(matches!(
        receiver.recv_timeout(rv::default_timeout()).unwrap().0,
        ScreenInstruction::AgentEventProjects(18, projects) if projects.is_empty()
    ));
}

/// Stamp the budget before the bridge can release any of its fields.
struct StartCollection(Arc<std::sync::OnceLock<Instant>>);
impl Drop for StartCollection {
    fn drop(&mut self) {
        self.0.get_or_init(Instant::now);
    }
}
struct BridgeOwner {
    start: Arc<std::sync::OnceLock<Instant>>,
    owner: Option<rv::Owner>,
    release: Option<channels::Sender<()>>,
    after_slot: Option<std::thread::ThreadId>,
}
impl Drop for BridgeOwner {
    fn drop(&mut self) {
        if let Some(mut owner) = self.owner.take() {
            owner.start(*self.start.get_or_init(Instant::now));
            if let Some(slot) = self.after_slot
                && !owner.until(owner.by(2), |r| {
                    r.marked(slot, "shutdown") && r.joined(slot) == Some(true)
                })
            {
                owner.error("disposer release fallback")
            }
            if self
                .release
                .take()
                .is_none_or(|tx| tx.try_send(()).is_err())
            {
                owner.error("map release failed")
            }
            owner.finish()
        }
    }
}
// Keep bridge movable. In particular neither guard runs at a consuming
// wait_for_cleanup until the caller releases any outstanding work.
struct TestBridge {
    _start: StartCollection,
    bridge: PluginBridge,
    collection: BridgeOwner,
    _receivers: Vec<Box<dyn std::any::Any>>,
    _dirs: Vec<tempfile::TempDir>,
}

impl TestBridge {
    /// Make `clients` the connected ones without loading anything for them, each with the
    /// attachment token that `add_client` would register: a connected client always has one.
    fn connect(&self, clients: &[ClientId]) {
        for client in clients {
            self.bridge.reserve_client(*client);
        }
        *self.bridge.connected_clients.lock().unwrap() = clients.to_vec();
    }

    fn hold_executor(&self, plugin: PluginId) -> std::sync::mpsc::SyncSender<()> {
        let (entered, started) = std::sync::mpsc::sync_channel(1);
        let (release, gate) = std::sync::mpsc::sync_channel(1);
        self.bridge
            .plugin_executor
            .execute_for_plugin(plugin, move |_, _, _| {
                entered.send(()).unwrap();
                gate.recv_timeout(yinz_test_support::default_timeout())
                    .unwrap();
            });
        started.recv_timeout(rv::default_timeout()).unwrap();
        release
    }

    fn pipe(&mut self, plugin: PluginId, name: &str) {
        let (shutdown, _) = tokio::sync::mpsc::channel(1);
        self.bridge
            .pipe_messages(
                vec![(
                    Some(plugin),
                    None,
                    PipeMessage::new(PipeSource::Cli(name.into()), name, &None, &None, true),
                )],
                shutdown,
                None,
            )
            .unwrap();
    }

    fn pipe_outcomes(&mut self) -> PipeOutcomes {
        let mut outcomes = vec![];
        for (instruction, _) in self.receiver::<PluginInstruction>().try_iter() {
            match instruction {
                PluginInstruction::PipeCompleted(completion) => {
                    outcomes.extend(self.bridge.update_cli_pipe_state(vec![completion]))
                },
                PluginInstruction::ReleasePluginInstancePipes(plugin, instance) => {
                    outcomes.extend(self.bridge.release_plugin_instance_pipes(plugin, instance))
                },
                _ => {},
            }
        }
        outcomes.extend(self.receiver::<ServerInstruction>().try_iter().filter_map(
            |(instruction, _)| match instruction {
                ServerInstruction::UnblockCliPipeInput(pipe) => Some((pipe, Ok(()))),
                ServerInstruction::CliPipeError(pipe, error) => Some((pipe, Err(error))),
                _ => None,
            },
        ));
        outcomes
    }

    fn pipe_acknowledgements(&mut self) -> Vec<String> {
        self.pipe_outcomes()
            .into_iter()
            .map(|(pipe, result)| {
                result.unwrap();
                pipe
            })
            .collect()
    }

    fn pipe_failures(&mut self) -> Vec<String> {
        self.pipe_outcomes()
            .into_iter()
            .map(|(pipe, result)| {
                assert!(result.is_err(), "unexpected success for {pipe}");
                pipe
            })
            .collect()
    }

    fn complete(&mut self, completions: Vec<PipeCompletion>) -> Vec<String> {
        let outcomes = self.bridge.update_cli_pipe_state(completions);
        self.successes(outcomes)
    }

    fn retire(&mut self, plugin: PluginId, instance: PluginInstanceId) -> Vec<String> {
        let outcomes = self.bridge.release_plugin_instance_pipes(plugin, instance);
        self.successes(outcomes)
    }

    fn successes(&self, outcomes: PipeOutcomes) -> Vec<String> {
        let mut successes = vec![];
        for (pipe, result) in outcomes {
            match result {
                Ok(()) => successes.push(pipe),
                Err(error) => self.bridge.send_pipe_outcomes(vec![(pipe, Err(error))]),
            }
        }
        successes
    }

    fn errors(&self) -> Vec<String> {
        self.receiver::<ServerInstruction>()
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ServerInstruction::CliPipeError(pipe, _) => Some(pipe),
                _ => None,
            })
            .collect()
    }

    fn instance_id(&self, plugin: PluginId, client: ClientId) -> PluginInstanceId {
        self.bridge
            .plugin_map
            .lock()
            .unwrap()
            .pipe_instances()
            .into_iter()
            .find(|((id, owner, _, _), _)| *id == plugin && *owner == client)
            .unwrap()
            .1
    }

    fn receiver<T: 'static>(
        &self,
    ) -> channels::Receiver<(T, yinz_types::diagnostics::ErrorContext)> {
        self._receivers
            .iter()
            .find_map(|receiver| {
                receiver
                    .downcast_ref::<channels::Receiver<(T, yinz_types::diagnostics::ErrorContext)>>(
                    )
            })
            .unwrap()
            .clone()
    }

    fn settle(&self, plugin_id: PluginId) {
        let (send, receive) = std::sync::mpsc::channel();
        self.bridge
            .plugin_executor
            .execute_for_plugin(plugin_id, move |_, _, _| {
                send.send(()).unwrap();
            });
        receive.recv_timeout(rv::default_timeout()).unwrap();
    }

    fn owner(&mut self) -> &mut rv::Owner {
        self.collection.owner.as_mut().unwrap()
    }
    fn witness(&self) -> rv::Witness {
        self.collection.owner.as_ref().unwrap().witness.clone()
    }
    fn new() -> Self {
        let owner = rv::Owner::new();
        let (to_pty, receive_pty) = channels::unbounded();
        let (to_screen, receive_screen) = channels::unbounded();
        let (to_plugin, receive_plugin) = channels::unbounded();
        let (to_server, receive_server) = channels::unbounded();
        let (to_pty_writer, receive_pty_writer) = channels::unbounded();
        let (to_background_jobs, receive_background_jobs) = channels::unbounded();
        let senders = ThreadSenders {
            context: Some(crate::test_env::test_context()),
            launches: Default::default(),
            to_pty: Some(SenderWithContext::new(to_pty)),
            to_screen: Some(SenderWithContext::new(to_screen)),
            to_plugin: Some(SenderWithContext::new(to_plugin)),
            to_server: Some(SenderWithContext::new(to_server)),
            to_pty_writer: Some(SenderWithContext::new(to_pty_writer)),
            to_background_jobs: Some(SenderWithContext::new(to_background_jobs)),
            session: Default::default(),
            session_checkpoint: Default::default(),
            session_ownership: None,
            session_update_quiesced: Default::default(),
            agent_reports_sealed: Default::default(),
        };
        let data_dir = tempdir().unwrap();
        yinz_runtime::builtin_generation::install(data_dir.path()).unwrap();
        let data_access = Arc::new(DataAccess::sqlite(data_dir.path()));
        let scope = owner.scope();
        let bridge = PluginBridge::new(
            senders,
            data_dir.path().to_path_buf(),
            data_access,
            PathBuf::from("."),
            PathBuf::from("."),
            BTreeMap::new(),
            None,
            None,
            None,
            vec![],
            vec![],
            InputMode::Normal,
            Keybinds::default(),
            PluginAliases::default(),
            crate::ServerSession::Fixed(Default::default()),
        )
        .unwrap();
        drop(scope);
        let start = Arc::new(std::sync::OnceLock::new());
        let (release, wait) = channels::bounded(1);
        let (ready, started) = channels::bounded(1);
        let map = bridge.plugin_map.clone();
        let life = owner.life.clone();
        let disposer = std::thread::Builder::new()
            .name("map disposer".into())
            .spawn(move || {
                let _ = ready.try_send(());
                let _ = wait.recv();
                if Arc::strong_count(&map) == 1 {
                    life.mark("sole map")
                }
                drop(map);
                life.mark("map dropped");
            });
        match disposer {
            Ok(h) => owner.life.handle("disposer", h),
            Err(e) => {
                owner.error(format!("map disposer spawn: {e}"));
                drop(bridge);
                owner.finish();
                panic!("no disposer")
            },
        }
        let test = TestBridge {
            _start: StartCollection(start.clone()),
            bridge,
            collection: BridgeOwner {
                start,
                owner: Some(owner),
                release: Some(release),
                after_slot: None,
            },
            _receivers: vec![
                Box::new(receive_pty),
                Box::new(receive_screen),
                Box::new(receive_plugin),
                Box::new(receive_server),
                Box::new(receive_pty_writer),
                Box::new(receive_background_jobs),
            ],
            _dirs: vec![data_dir],
        };
        started
            .recv_timeout(rv::remaining(Duration::from_secs(5)))
            .unwrap();
        test
    }
}

#[test]
fn pane_hook_lookup_tracks_loading_live_and_retiring_instances() {
    use yinz_types::input::hooks::HookPoint;
    let mut test = TestBridge::new();
    let point = HookPoint::AgentExit;
    let pane = PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(7));
    let plugin = PluginId::new(1);
    let client = ClientId::new(1);
    test.bridge.add_client(client).unwrap();
    test.bridge.pane_hooks.insert((point, pane), plugin);
    test.bridge.loading_plugins.insert((plugin, run_plugin()));
    assert_eq!(test.bridge.pane_hook_instance(point, pane), Some(plugin));
    assert_eq!(
        test.bridge.pane_hook_instance(HookPoint::PaneExit, pane),
        None
    );
    assert_eq!(
        test.bridge.pane_hook_instance(
            point,
            PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(8))
        ),
        None
    );

    let context = test.peer_context(1, 1, "declared");
    test.load(context).unwrap();
    test.bridge.loading_plugins.clear();
    assert_eq!(test.bridge.pane_hook_instance(point, pane), Some(plugin));
    let instance = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(plugin, Some(client))
        .unwrap();
    instance.lock().unwrap().mark_failed();
    assert_eq!(test.bridge.pane_hook_instance(point, pane), None);

    // Unload must release the association before its queued guest cleanup can run.
    test.bridge.pane_hooks.insert((point, pane), plugin);
    let release = test.hold_executor(plugin);
    test.bridge.unload_plugin(plugin).unwrap();
    assert_eq!(test.bridge.pane_hook_instance(point, pane), None);
    release.send(()).unwrap();
}

#[test]
fn unloading_a_plugin_does_not_block_pipe_completion_on_an_unrelated_data_operation() {
    use yinz_storage::plugin_data_store::SqlitePluginDataBackend;
    use yinz_types::plugin_data::{
        AttrDef, DataError, DataValue, EntityDef, FetchRequest, Mutation, WatchMode,
    };

    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let client = ClientId::new(1);
    let (entered, blocked) = channels::bounded(1);
    let (release, wait) = channels::bounded(1);
    let released_by_unload = Arc::new(AtomicBool::new(false));
    let observed = released_by_unload.clone();
    let backend = SqlitePluginDataBackend::with_clock(test._dirs[0].path(), move || {
        entered.send(()).unwrap();
        // Hold a real data operation until unload returns; the timeout breaks the old deadlock.
        observed.store(
            wait.recv_timeout(Duration::from_secs(10)).is_ok(),
            Ordering::SeqCst,
        );
        1
    });
    test.bridge.data_access = Arc::new(DataAccess::from_backend(Arc::new(backend)));
    let store = test.bridge.data_access.plugin_data().clone();
    store
        .define_entity(
            "shared:test",
            "test",
            &EntityDef::new("item", 1).attr(AttrDef::text("value")),
            false,
        )
        .unwrap();
    test.bridge.add_client(client).unwrap();
    let context = test.peer_context(1, 1, "recipient");
    test.load(context).unwrap();
    let generation = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(plugin, Some(client))
        .unwrap()
        .lock()
        .unwrap()
        .generation()
        .unwrap();
    let watch = store
        .register_watch(
            "shared:test",
            plugin,
            client,
            FetchRequest::entity("item"),
            WatchMode::Rows,
        )
        .unwrap();
    test.bridge
        .watch_generations
        .lock()
        .unwrap()
        .insert(watch.watch_id, generation);
    test.pipe(plugin, "completed-before-unload");
    test.settle(plugin);

    let writer_store = store.clone();
    let writer = std::thread::spawn(move || {
        writer_store
            .apply(
                "shared:test",
                &[Mutation::Put {
                    entity: "item".into(),
                    uid: None,
                    values: vec![("value".into(), DataValue::Text("ready".into()))],
                    expect_rev: None,
                }],
            )
            .unwrap();
    });
    blocked.recv_timeout(rv::default_timeout()).unwrap();
    test.bridge.unload_plugin(plugin).unwrap();
    let acknowledgements = test.pipe_acknowledgements();
    release.send(()).unwrap();
    writer.join().unwrap();
    assert!(
        released_by_unload.load(Ordering::SeqCst),
        "plugin unload waited for the unrelated data operation before draining pipe completion"
    );
    assert_eq!(acknowledgements, ["completed-before-unload"]);
    loop {
        let (instruction, _) = test
            .receiver::<PluginInstruction>()
            .recv_timeout(rv::default_timeout())
            .unwrap();
        if matches!(instruction, PluginInstruction::ReleasePluginInstancePipes(id, _) if id == plugin)
        {
            break;
        }
    }
    assert!(matches!(
        store.unregister_watch(plugin, watch.watch_id),
        Err(DataError::InvalidQuery(_))
    ));
    assert!(!test
        .bridge
        .watch_generations
        .lock()
        .unwrap()
        .contains_key(&watch.watch_id));
}

#[test]
fn unload_watchdog_does_not_keep_disposed_instances_alive() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let client = ClientId::new(1);
    test.bridge.add_client(client).unwrap();
    let context = test.peer_context(1, 1, "declared");
    test.load(context).unwrap();
    let instance = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(plugin, Some(client))
        .unwrap();
    let owners = Arc::strong_count(&instance);
    arm_unload_watchdog(
        plugin,
        Arc::new(AtomicBool::new(false)),
        vec![instance.clone()],
    );
    assert_eq!(
        Arc::strong_count(&instance),
        owners,
        "an observer must not retain a disposed plugin or its temporary directory"
    );
    test.bridge.unload_plugin(plugin).unwrap();
}

#[test]
fn pane_render_history_survives_deferred_clients() {
    use yinz_types::{data::PaneId, internal_ids::TerminalId};

    let mut test = TestBridge::new();
    let first = ClientId::new(1);
    let second = ClientId::new(2);
    let pane = PaneId::Terminal(TerminalId::new(1));
    let closed_pane = PaneId::Terminal(TerminalId::new(2));
    let contents = PaneContents {
        viewport: vec!["unchanged".into()],
        ..Default::default()
    };
    let changed = PaneContents {
        viewport: vec!["changed".into()],
        ..Default::default()
    };
    let (shutdown, _receiver) = tokio::sync::mpsc::channel(1);
    let mut report = PaneRenderReport::default();
    report.add_pane_contents(&[first, second], pane, contents.clone());
    report.add_pane_contents(&[first], closed_pane, contents);
    test.bridge
        .handle_pane_render_report(report.clone(), shutdown.clone())
        .unwrap();

    // All clients can be deferred, or just one while another continues rendering.
    test.bridge
        .handle_pane_render_report(PaneRenderReport::default(), shutdown.clone())
        .unwrap();
    let mut partial = PaneRenderReport::default();
    partial.add_pane_contents(&[second], pane, changed.clone());
    test.bridge
        .handle_pane_render_report(partial, shutdown.clone())
        .unwrap();
    report.add_pane_contents(&[second], pane, changed.clone());
    assert!(test
        .bridge
        .get_changed_panes_per_client(
            &report.all_pane_contents,
            test.bridge
                .previous_pane_render_report
                .as_ref()
                .map(|r| &r.all_pane_contents),
        )
        .is_empty());

    // Resuming replaces this client's pane map, so closed panes disappear from history.
    report
        .all_pane_contents
        .get_mut(&first)
        .unwrap()
        .remove(&closed_pane);
    test.bridge
        .handle_pane_render_report(report.clone(), shutdown)
        .unwrap();
    assert_eq!(
        test.bridge.previous_pane_render_report.as_ref(),
        Some(&report)
    );

    report.add_pane_contents(&[first], pane, changed.clone());
    let expected = HashMap::from([(first, HashMap::from([(pane, changed)]))]);
    assert_eq!(
        test.bridge.get_changed_panes_per_client(
            &report.all_pane_contents,
            test.bridge
                .previous_pane_render_report
                .as_ref()
                .map(|r| &r.all_pane_contents),
        ),
        expected,
    );
    test.bridge.remove_client(first);
    assert!(!test
        .bridge
        .previous_pane_render_report
        .as_ref()
        .unwrap()
        .all_pane_contents
        .contains_key(&first));
}

#[test]
fn manifest_bridge_cancelled_load_never_leaves_a_cached_pipe_recipient() {
    for pipe_before_disconnect in [false, true] {
        let mut test = TestBridge::new();
        let plugin = PluginId::new(1);
        let first = ClientId::new(1);
        let second = ClientId::new(2);
        test.bridge.add_client(first).unwrap();
        let context = test.peer_context(1, 1, "recipient");
        test.load(context).unwrap();
        let release = test.hold_executor(plugin);
        test.bridge.add_client(second).unwrap();
        if pipe_before_disconnect {
            test.pipe(plugin, "cancelled-load");
        }
        test.bridge.remove_client(second);
        if !pipe_before_disconnect {
            test.pipe(plugin, "cancelled-load");
        }
        assert!(test.pipe_acknowledgements().is_empty());
        release.send(()).unwrap();
        test.settle(plugin);
        assert!(!test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .contains(plugin, second));
        test.finish_reload(plugin);
        assert_eq!(test.pipe_acknowledgements(), ["cancelled-load"]);
        assert!(test.pipe_acknowledgements().is_empty());
        assert!(test.bridge.pending_pipes.take_ready().is_empty());
    }
}

#[test]
fn old_cleanup_and_render_acknowledgements_cannot_release_a_reconnected_instance() {
    for source in ["declared", "recipient"] {
        let mut test = TestBridge::new();
        let plugin = PluginId::new(1);
        let client = ClientId::new(1);
        test.bridge.add_client(client).unwrap();
        test.bridge.add_client(ClientId::new(2)).unwrap();
        for client in [1, 2] {
            let context = test.peer_context(1, client, source);
            test.load(context).unwrap();
        }
        let old_instance = test.instance_id(plugin, client);
        test.pipe(plugin, "reused-pipe");
        test.settle(plugin);
        let old_completions: Vec<_> = test
            .receiver::<PluginInstruction>()
            .try_iter()
            .filter_map(|(instruction, _)| {
                if let PluginInstruction::PipeCompleted(completion) = instruction {
                    Some(vec![completion])
                } else {
                    None
                }
            })
            .flatten()
            .collect();
        assert_eq!(test.complete(old_completions.clone()), ["reused-pipe"]);
        test.bridge.remove_client(client);
        test.settle(plugin);
        let removals: Vec<_> = test
            .receiver::<PluginInstruction>()
            .try_iter()
            .filter_map(|(instruction, _)| {
                if let PluginInstruction::ReleasePluginInstancePipes(id, instance) = instruction {
                    Some((id, instance))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(removals, [(plugin, old_instance)]);
        test.bridge.add_client(client).unwrap();
        test.settle(plugin);
        let replacement = test.instance_id(plugin, client);
        assert_ne!(replacement, old_instance);
        // Hold cached replay, then deliver the old instance's deferred messages.
        test.pipe(plugin, "reused-pipe");
        assert!(test.retire(plugin, old_instance).is_empty());
        assert!(test.complete(old_completions.clone()).is_empty());
        let release = test.hold_executor(plugin);
        let (shutdown, _) = tokio::sync::mpsc::channel(1);
        test.bridge
            .apply_cached_events(vec![plugin], false, shutdown.clone())
            .unwrap();
        test.bridge
            .apply_cached_events(vec![plugin], true, shutdown)
            .unwrap();
        assert!(test.retire(plugin, old_instance).is_empty());
        assert!(test.complete(old_completions).is_empty());
        assert!(test.pipe_acknowledgements().is_empty());
        release.send(()).unwrap();
        test.settle(plugin);
        assert_eq!(test.pipe_acknowledgements(), ["reused-pipe"]);
    }
}

#[test]
fn cached_pipe_without_an_instance_fails_on_replay_or_load_failure() {
    for failed in [false, true] {
        let mut test = TestBridge::new();
        let plugin = PluginId::new(1);
        test.bridge.loading_plugins.insert((plugin, run_plugin()));
        test.bridge.cache_plugin_events(plugin);
        test.pipe(plugin, "no-instance");
        assert!(test.pipe_acknowledgements().is_empty());
        if failed {
            test.bridge
                .plugin_failed(plugin, None, None, None, "load failed".into(), true)
                .unwrap();
        } else {
            let (shutdown, _) = tokio::sync::mpsc::channel(1);
            test.bridge
                .apply_cached_events(vec![plugin], false, shutdown)
                .unwrap();
        }
        assert_eq!(test.pipe_failures(), ["no-instance"]);
        assert!(test.bridge.pending_pipes.take_ready().is_empty());
        test.pipe(plugin, "no-instance");
        assert_eq!(test.pipe_failures(), ["no-instance"]);
    }
}

#[test]
fn load_failure_reports_each_cached_request_once_without_acknowledging() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let load = test.bridge.begin_plugin_load(plugin);
    test.bridge.loading_plugins.insert((plugin, run_plugin()));
    test.bridge.cache_plugin_events(plugin);
    for pipe in ["first", "second", "first"] {
        test.pipe(plugin, pipe);
    }
    assert!(test.receiver::<ServerInstruction>().try_recv().is_err());
    test.bridge
        .plugin_failed(plugin, Some(load), None, None, "load failed".into(), true)
        .unwrap();
    let messages: Vec<_> = test
        .receiver::<ServerInstruction>()
        .try_iter()
        .map(|(instruction, _)| instruction)
        .collect();
    for pipe in ["first", "second"] {
        let replies: Vec<_> = messages
            .iter()
            .filter_map(|instruction| match instruction {
                ServerInstruction::CliPipeError(id, error) if id == pipe => {
                    assert_eq!(error, "load failed");
                    Some("error")
                },
                ServerInstruction::UnblockCliPipeInput(id) if id == pipe => Some("ack"),
                _ => None,
            })
            .collect();
        assert_eq!(
            replies,
            vec!["error"; if pipe == "first" { 2 } else { 1 }],
            "{pipe}: {messages:?}"
        );
    }
    assert!(test.bridge.pending_pipes.take_ready().is_empty());
}

#[test]
fn resolution_failure_reports_each_cached_request_without_acknowledging() {
    for (run, diagnostic) in [
        (
            Some(RunPlugin {
                location: RunPluginLocation::Yinz(PluginTag::new("not-a-builtin")),
                ..Default::default()
            }),
            "Failed to resolve plugin: not-a-builtin",
        ),
        (None, "Failed to resolve plugin alias"),
    ] {
        let mut test = TestBridge::new();
        let ui_client = ClientId::new(1);
        test.bridge.add_client(ui_client).unwrap();
        let (plugin, client) = test
            .bridge
            .load_plugin(
                &run,
                None,
                Size::default(),
                None,
                false,
                Some(ClientId::new(2)),
                shown(),
            )
            .unwrap();
        assert_eq!(client, ui_client);
        for _ in 0..2 {
            test.pipe(plugin, "resolution-failure");
        }
        assert!(
            !test
                .receiver::<ServerInstruction>()
                .try_iter()
                .any(|(instruction, _)| {
                    matches!(
                        instruction,
                        ServerInstruction::CliPipeError(..)
                            | ServerInstruction::UnblockCliPipeInput(_)
                    )
                }),
            "pipe completed before PluginFailed: {diagnostic}"
        );
        assert_eq!(
            test.bridge.cached_events_for_pending_plugins[&plugin].len(),
            2
        );

        let PluginInstruction::PluginFailed {
            plugin_id,
            load_id,
            generation,
            instance_id,
            error,
            failed_to_load,
            ..
        } = test.receiver::<PluginInstruction>().try_recv().unwrap().0
        else {
            panic!("expected PluginFailed for {diagnostic}");
        };
        assert_eq!(plugin_id, plugin);
        assert!(failed_to_load);
        assert!(error.contains(diagnostic), "{error}");
        test.bridge
            .plugin_failed(
                plugin_id,
                load_id,
                generation,
                instance_id,
                error.clone(),
                failed_to_load,
            )
            .unwrap();
        let replies: Vec<_> = test
            .receiver::<ServerInstruction>()
            .try_iter()
            .map(|(instruction, _)| match instruction {
                ServerInstruction::CliPipeError(pipe, message) => {
                    assert_eq!(pipe, "resolution-failure");
                    assert_eq!(message, error);
                    "error"
                },
                ServerInstruction::UnblockCliPipeInput(pipe) => {
                    assert_eq!(pipe, "resolution-failure");
                    "ack"
                },
                other => panic!("unexpected reply: {other:?}"),
            })
            .collect();
        assert_eq!(replies, ["error", "error"]);
        assert!(test.bridge.cached_events_for_pending_plugins.is_empty());
        assert!(test.bridge.pending_pipes.take_ready().is_empty());
    }
}

#[test]
fn reload_and_runtime_failure_release_explicit_holds_after_output() {
    for reload in [false, true] {
        let mut test = TestBridge::new();
        let plugin = PluginId::new(1);
        let client = ClientId::new(1);
        test.bridge.add_client(client).unwrap();
        let context = test.peer_context(1, 1, "hold");
        test.load(context).unwrap();
        test.pipe(plugin, "held");
        test.settle(plugin);
        assert!(test.receiver::<ServerInstruction>().try_iter().any(|(instruction, _)| {
            matches!(instruction, ServerInstruction::CliPipeOutput(_, ref output) if output == "reply before retirement")
        }));
        assert!(
            test.pipe_acknowledgements().is_empty(),
            "an explicit hold must survive callback completion"
        );
        let original = test.instance_id(plugin, client);
        if reload {
            test.bridge.reload_plugin_with_id(plugin).unwrap();
            test.finish_reload(plugin);
            assert_ne!(test.instance_id(plugin, client), original);
        } else {
            let (shutdown, _) = tokio::sync::mpsc::channel(1);
            test.bridge
                .update_plugins(
                    vec![(
                        Some(plugin),
                        Some(client),
                        Event::CustomMessage("fail".into(), String::new()),
                    )],
                    shutdown,
                )
                .unwrap();
            test.settle(plugin);
            let mut failed = false;
            for (instruction, _) in test
                .receiver::<PluginInstruction>()
                .try_iter()
                .collect::<Vec<_>>()
            {
                if let PluginInstruction::PluginFailed {
                    plugin_id,
                    generation,
                    instance_id,
                    error,
                    failed_to_load,
                    ..
                } = instruction
                {
                    failed = true;
                    test.bridge
                        .plugin_failed(
                            plugin_id,
                            None,
                            generation,
                            instance_id,
                            error,
                            failed_to_load,
                        )
                        .unwrap();
                }
            }
            assert!(failed);
            test.settle(plugin);
        }
        assert_eq!(test.pipe_failures(), ["held"]);
        assert!(test.retire(plugin, original).is_empty());
    }
}

#[test]
fn stale_loader_results_cannot_drop_or_replay_a_replacements_cached_pipe() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let old_load = test.bridge.begin_plugin_load(plugin);
    let new_load = test.bridge.begin_plugin_load(plugin);
    test.bridge.loading_plugins.insert((plugin, run_plugin()));
    test.bridge.cache_plugin_events(plugin);
    test.pipe(plugin, "replacement");
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge
        .apply_cached_events_for_load(old_load, vec![plugin], false, shutdown.clone())
        .unwrap();
    test.bridge
        .plugin_failed(
            plugin,
            Some(old_load),
            None,
            None,
            "obsolete failure".into(),
            true,
        )
        .unwrap();
    assert!(test.receiver::<ServerInstruction>().try_recv().is_err());
    assert!(test.pipe_acknowledgements().is_empty());
    assert_eq!(
        test.bridge.cached_events_for_pending_plugins[&plugin].len(),
        1
    );
    let context = test.peer_context(1, 1, "declared");
    test.load(context).unwrap();
    test.bridge
        .apply_cached_events_for_load(new_load, vec![plugin], false, shutdown.clone())
        .unwrap();
    test.bridge
        .apply_cached_events_for_load(new_load, vec![plugin], true, shutdown)
        .unwrap();
    test.settle(plugin);
    assert_eq!(test.pipe_acknowledgements(), ["replacement"]);
}

#[test]
fn loading_failure_notifications_wait_for_the_current_load_identity() {
    for superseded in [false, true] {
        let mut test = TestBridge::new();
        let plugin = PluginId::new(1);
        test.owns_pane(plugin);
        let load = test.bridge.begin_plugin_load(plugin);
        handle_plugin_loading_failure(
            &test.bridge.senders,
            Some(load),
            plugin,
            crate::plugin_map::CANCELLED_BY_HOST,
            Some(ClientId::new(1)),
        );
        assert!(test.receiver::<ScreenInstruction>().is_empty());
        assert!(test.receiver::<BackgroundJob>().is_empty());
        if superseded {
            test.bridge.begin_plugin_load(plugin);
        }
        let PluginInstruction::PluginFailed {
            plugin_id,
            load_id,
            generation,
            instance_id,
            error,
            failed_to_load,
            ..
        } = test.receiver::<PluginInstruction>().try_recv().unwrap().0
        else {
            panic!("expected loading failure");
        };
        test.bridge
            .plugin_failed(
                plugin_id,
                load_id,
                generation,
                instance_id,
                error,
                failed_to_load,
            )
            .unwrap();
        assert_eq!(
            test.receiver::<ScreenInstruction>().try_iter().any(|(instruction, _)| {
                matches!(instruction, ScreenInstruction::UpdatePluginLoadingStage(id, indication)
                    if id == plugin && indication.is_error())
            }),
            !superseded,
        );
        assert_eq!(
            test.receiver::<BackgroundJob>().try_iter().any(|(instruction, _)| {
                matches!(instruction, BackgroundJob::StopPluginLoadingAnimation(id) if id == plugin)
            }),
            !superseded,
        );
    }
}

#[test]
fn eof_lookup_finds_loading_plugins_without_starting_a_replacement() {
    let mut test = TestBridge::new();
    let run = RunPlugin {
        location: RunPluginLocation::File(PathBuf::from("/pipe-recipient.scm")),
        ..Default::default()
    };
    let id = PluginId::new(7);
    for loading in [false, true] {
        if loading {
            test.bridge.loading_plugins.insert((id, run.clone()));
        }
        let recipients = test
            .bridge
            .get_or_load_plugins(
                RunPluginOrAlias::RunPlugin(run.clone()),
                Size::default(),
                None,
                false,
                true,
                None,
                None,
                None,
                Some(ClientId::new(1)),
                None,
                false,
                false,
            )
            .unwrap();
        assert_eq!(recipients, if loading { vec![(id, None)] } else { vec![] });
        assert_eq!(test.bridge.next_plugin_id, 0);
        assert!(test.receiver::<ScreenInstruction>().is_empty());
        assert!(test.receiver::<ServerInstruction>().is_empty());
    }
    test.bridge.loading_plugins.clear();
}

#[test]
fn detached_cached_cli_pipe_during_loading_is_acknowledged_once() {
    detached_cached_cli_pipe(true, false);
}

#[test]
fn detached_cached_cli_pipe_during_permission_caching_is_acknowledged_once() {
    detached_cached_cli_pipe(false, false);
}

#[test]
fn detached_cached_cli_pipe_unloaded_during_loading_fails_once() {
    detached_cached_cli_pipe(true, true);
}

#[test]
fn detached_cached_cli_pipe_unloaded_during_permission_caching_fails_once() {
    detached_cached_cli_pipe(false, true);
}

fn detached_cached_cli_pipe(loading: bool, unload: bool) {
    for shared in [false, true] {
        let mut test = TestBridge::new();
        let owner = ClientId::new(7);
        test.bridge.add_client(owner).unwrap();
        let id = PluginId::new(test.bridge.next_plugin_id);
        let path = yinz_test_support::stage_sdk_peer(
            test._dirs[0].path(),
            "recipient",
            r#"permissions "ReadCliPipes""#,
        );
        let mut run = RunPlugin {
            location: RunPluginLocation::File(path),
            ..Default::default()
        };
        if shared {
            run.configuration.insert("shared", "true");
        }

        // Hold the loader before it can create a PluginMap entry.
        test.bridge.plugin_executor.register_plugin(id);
        let (entered, started) = std::sync::mpsc::sync_channel(1);
        let (release, gate) = std::sync::mpsc::sync_channel(1);
        test.bridge
            .plugin_executor
            .execute_for_plugin(id, move |_, _, _| {
                entered.send(()).unwrap();
                gate.recv_timeout(yinz_test_support::default_timeout())
                    .unwrap();
            });
        started.recv_timeout(rv::default_timeout()).unwrap();
        assert_eq!(
            test.bridge
                .load_plugin(
                    &Some(run),
                    None,
                    Size { rows: 5, cols: 20 },
                    None,
                    false,
                    Some(owner),
                    shown(),
                )
                .unwrap(),
            (id, owner)
        );
        if !loading {
            release.send(()).unwrap();
            test.finish_reload(id);

            test.bridge.cache_plugin_events(id);
        }
        let loaded = (!loading).then(|| test.instance_id(id, owner));
        test.bridge.remove_client(owner);
        assert!(test.bridge.connected_clients.lock().unwrap().is_empty());
        if shared {
            assert_eq!(test.bridge.all_plugin_ids().is_empty(), loading);
        } else {
            assert!(!test.bridge.plugin_map.lock().unwrap().contains(id, owner));
        }
        let plugin = test.receiver::<PluginInstruction>();
        plugin.try_iter().for_each(drop);
        let (shutdown, _) = tokio::sync::mpsc::channel(1);
        let pipe = "detached_pipe";
        // CliPipe addressed to plugin_<id> routes with a plugin ID and no client target.
        test.bridge
            .pipe_messages(
                vec![(
                    Some(id),
                    None,
                    PipeMessage::new(PipeSource::Cli(pipe.into()), "cached", &None, &None, true),
                )],
                shutdown.clone(),
                None,
            )
            .unwrap();
        assert_eq!(
            test.bridge.cached_events_for_pending_plugins[&id].len(),
            usize::from(shared || loading),
        );
        assert!(!plugin
            .try_iter()
            .any(|(instruction, _)| matches!(instruction, PluginInstruction::PipeCompleted(_))));

        let mut late = None;
        let mut acknowledgements = vec![];
        let mut failures = test.pipe_failures();
        assert_eq!(
            failures,
            if !shared && !loading {
                vec![pipe]
            } else {
                vec![]
            }
        );
        if unload {
            test.bridge.unload_plugin(id).unwrap();
            failures.extend(test.pipe_failures());
            assert_eq!(failures, [pipe]);
        }
        if loading {
            release.send(()).unwrap();
        }
        if !unload {
            test.settle(id);
            test.bridge
                .apply_cached_events(vec![id], false, shutdown.clone())
                .unwrap();
            if !loading && shared {
                assert!(test
                    .bridge
                    .cached_events_for_pending_plugins
                    .contains_key(&id));
            }
        }
        test.bridge
            .apply_cached_events(vec![id], true, shutdown)
            .unwrap();

        if !unload {
            test.settle(id);
            let completions: Vec<_> = plugin
                .try_iter()
                .flat_map(|(instruction, _)| match instruction {
                    PluginInstruction::PipeCompleted(completion) => vec![completion],
                    _ => vec![],
                })
                .collect();
            if shared {
                assert_eq!(completions.len(), 1);
                assert_eq!(completions[0].plugin_id, id);
                late = Some(completions[0].clone());
                acknowledgements.extend(test.complete(completions));
            } else {
                assert!(completions.is_empty());
            }
        }
        failures.extend(test.pipe_failures());
        assert_eq!(
            acknowledgements,
            if unload || !shared {
                vec![]
            } else {
                vec![pipe]
            }
        );
        assert_eq!(
            failures,
            if unload || !shared {
                vec![pipe]
            } else {
                vec![]
            }
        );
        // A completion arriving after replay or unload must not acknowledge again.
        let late = late.unwrap_or_else(|| {
            // Only a cancelled load without an instance needs a synthetic owner.
            pipe_completion(id, loaded.unwrap_or_default(), 1, PipeStateChange::NoChange)
        });
        assert!(test.bridge.update_cli_pipe_state(vec![late]).is_empty());
        assert!(test.pipe_outcomes().is_empty());
        if !unload {
            test.bridge.unload_plugin(id).unwrap();
        }
    }
}

#[test]
fn cached_cli_pipe_after_instance_removal_completes_without_unloading() {
    let mut test = TestBridge::new();
    let first = ClientId::new(7);
    let second = ClientId::new(8);
    test.bridge.add_client(first).unwrap();
    test.bridge.add_client(second).unwrap();
    let path = yinz_test_support::stage_sdk_peer(
        test._dirs[0].path(),
        "recipient",
        r#"permissions "ReadCliPipes""#,
    );
    let (id, _) = test
        .bridge
        .load_plugin(
            &Some(RunPlugin {
                location: RunPluginLocation::File(path),
                ..Default::default()
            }),
            None,
            Size { rows: 5, cols: 20 },
            None,
            false,
            Some(first),
            shown(),
        )
        .unwrap();
    // Keep the initial loader metadata and cached events until permissions arrive.
    test.bridge.cache_plugin_events(id);
    test.finish_reload(id);
    assert!(test.bridge.plugin_map.lock().unwrap().contains(id, first));
    assert!(test.bridge.plugin_map.lock().unwrap().contains(id, second));

    let first_instance = test.instance_id(id, first);
    test.bridge.remove_client(first);
    test.settle(id);
    assert_eq!(
        test.bridge
            .plugin_map
            .lock()
            .unwrap()
            .owner_client_ids_of_plugin_id(id),
        [second]
    );
    let plugin = test.receiver::<PluginInstruction>();
    let removals: Vec<_> = plugin
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::ReleasePluginInstancePipes(id, client) => Some((id, client)),
            _ => None,
        })
        .collect();
    assert_eq!(removals, [(id, first_instance)]);
    for (id, client) in removals {
        assert!(test.retire(id, client).is_empty());
    }

    let pipe = "after_instance_removal";
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge
        .pipe_messages(
            vec![(
                Some(id),
                None,
                PipeMessage::new(PipeSource::Cli(pipe.into()), "cached", &None, &None, true),
            )],
            shutdown.clone(),
            None,
        )
        .unwrap();
    assert_eq!(test.bridge.cached_events_for_pending_plugins[&id].len(), 1);
    test.bridge
        .apply_cached_events(vec![id], true, shutdown)
        .unwrap();
    test.settle(id);
    let completions: Vec<_> = plugin
        .try_iter()
        .flat_map(|(instruction, _)| match instruction {
            PluginInstruction::PipeCompleted(completion) => vec![completion],
            _ => vec![],
        })
        .collect();
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].instance_id, test.instance_id(id, second));
    assert_eq!(test.complete(completions.clone()), [pipe]);
    assert!(test.bridge.update_cli_pipe_state(completions).is_empty());
    assert!(test.pipe_outcomes().is_empty());
    assert_eq!(test.bridge.all_plugin_ids(), [(id, second)]);
    test.bridge.unload_plugin(id).unwrap();
}

#[test]
fn background_subscription_updates_preserve_other_events_and_remove_unsubscribed_events() {
    let mut test = TestBridge::new();
    let context = test.peer_context(1, 1, "subscriptions");
    test.load(context).unwrap();
    let registrations = test
        .receiver::<PluginInstruction>()
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::PluginSubscribedToEvents(_, _, requested, Some(current), ..) => {
                Some((requested, current))
            },
            _ => None,
        })
        .collect::<Vec<_>>();
    let pane = HashSet::from([EventType::PaneUpdate]);
    let tab = HashSet::from([EventType::TabUpdate]);
    assert_eq!(
        registrations,
        [
            (pane.clone(), pane),
            (
                tab.clone(),
                HashSet::from([EventType::PaneUpdate, EventType::TabUpdate])
            ),
            (HashSet::new(), tab),
            (HashSet::new(), HashSet::new()),
        ]
    );
    test.bridge.unload_plugin(PluginId::new(1)).unwrap();
}

#[test]
fn shared_background_subscriptions_follow_the_client_after_detach() {
    for reattach in [false, true] {
        let mut test = TestBridge::new();
        let plugin = PluginId::new(1);
        let owner = ClientId::new(1);
        let next_owner = ClientId::new(2);
        test.bridge.add_client(owner).unwrap();
        let mut context = test.peer_context(1, 1, "both");
        context
            .plugin_config
            .initial_userspace_configuration
            .insert("shared", "true");
        test.bridge.shared_plugin_ids.insert(plugin);
        test.load(context).unwrap();
        let receiver = test.receiver::<PluginInstruction>();
        let registrations = || {
            receiver
                .try_iter()
                .filter_map(|(instruction, _)| match instruction {
                    PluginInstruction::PluginSubscribedToEvents(
                        id,
                        client,
                        _,
                        Some(events),
                        ..,
                    ) if id == plugin => Some((client, events)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let events = HashSet::from([EventType::PaneUpdate, EventType::TabUpdate]);
        assert_eq!(registrations(), [(owner, events.clone())]);

        if !reattach {
            test.bridge.add_client(next_owner).unwrap();
        }
        test.bridge.remove_client(owner);
        if reattach {
            test.bridge.add_client(next_owner).unwrap();
        }
        test.settle(plugin);
        assert_eq!(
            registrations(),
            [(owner, HashSet::new()), (next_owner, events)]
        );
        test.bridge.unload_plugin(plugin).unwrap();
    }
}

#[test]
fn cached_shared_cli_pipe_after_rekey_uses_only_the_current_owner() {
    let mut test = TestBridge::new();
    let owner = ClientId::new(7);
    let new_owner = ClientId::new(8);
    test.bridge.add_client(owner).unwrap();
    let path = yinz_test_support::stage_sdk_peer(
        test._dirs[0].path(),
        "recipient",
        r#"permissions "ReadCliPipes""#,
    );
    let mut run = RunPlugin {
        location: RunPluginLocation::File(path),
        ..Default::default()
    };
    run.configuration.insert("shared", "true");
    let (id, _) = test
        .bridge
        .load_plugin(
            &Some(run),
            None,
            Size { rows: 5, cols: 20 },
            None,
            false,
            Some(owner),
            shown(),
        )
        .unwrap();
    // Initial permissions keep the loader's owner metadata and event cache alive.
    test.bridge.cache_plugin_events(id);
    test.finish_reload(id);
    let instance_id = test.instance_id(id, owner);
    let request = test.bridge.pending_pipes.begin("blocked");
    test.bridge
        .pending_pipes
        .processing(request, id, instance_id);
    let blocked = pipe_completion(id, instance_id, request, PipeStateChange::Block);
    assert!(test.complete(vec![blocked]).is_empty());
    test.bridge.add_client(new_owner).unwrap();
    test.bridge.remove_client(owner);
    test.settle(id);
    assert_eq!(
        test.bridge
            .plugin_map
            .lock()
            .unwrap()
            .owner_client_ids_of_plugin_id(id),
        [new_owner]
    );
    assert!(!test
        .receiver::<ServerInstruction>()
        .try_iter()
        .any(|(instruction, _)| matches!(instruction, ServerInstruction::UnblockCliPipeInput(_))));
    let unblocked = pipe_completion(id, instance_id, request, PipeStateChange::Unblock);
    assert_eq!(test.complete(vec![unblocked]), ["blocked"]);
    let pipe = "rekeyed_loading_pipe";
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge
        .pipe_messages(
            vec![(
                Some(id),
                None,
                PipeMessage::new(PipeSource::Cli(pipe.into()), "cached", &None, &None, true),
            )],
            shutdown.clone(),
            None,
        )
        .unwrap();
    assert!(matches!(
        &test.bridge.cached_events_for_pending_plugins[&id][0],
        EventOrPipeMessage::PipeMessage(None, _, _, _)
    ));
    test.bridge
        .apply_cached_events(vec![id], true, shutdown)
        .unwrap();
    test.settle(id);
    let completions: Vec<_> = test
        .receiver::<PluginInstruction>()
        .try_iter()
        .flat_map(|(instruction, _)| match instruction {
            PluginInstruction::PipeCompleted(completion) => vec![completion],
            _ => vec![],
        })
        .collect();
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].instance_id, instance_id);
    assert_eq!(test.complete(completions.clone()), [pipe]);
    assert!(test.bridge.update_cli_pipe_state(completions).is_empty());
    assert!(test.pipe_outcomes().is_empty());
    test.bridge.unload_plugin(id).unwrap();
}

#[test]
fn detaching_the_last_shared_client_keeps_processing_and_explicit_pipe_holds() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let client = ClientId::new(1);
    test.bridge.add_client(client).unwrap();
    let mut context = test.peer_context(1, 1, "declared");
    context
        .plugin_config
        .initial_userspace_configuration
        .insert("shared", "true");
    test.bridge.shared_plugin_ids.insert(plugin);
    test.load(context).unwrap();
    let instance = test.instance_id(plugin, client);
    let request = test.bridge.pending_pipes.begin("held");
    test.bridge
        .pending_pipes
        .processing(request, plugin, instance);
    assert!(test
        .complete(vec![pipe_completion(
            plugin,
            instance,
            request,
            PipeStateChange::Block
        )])
        .is_empty());
    test.bridge.remove_client(client);
    test.settle(plugin);
    assert_eq!(test.instance_id(plugin, client), instance);
    assert!(test.pipe_acknowledgements().is_empty());
    assert!(test.errors().is_empty());
    assert_eq!(
        test.complete(vec![pipe_completion(
            plugin,
            instance,
            request,
            PipeStateChange::Unblock
        )]),
        ["held"]
    );
    test.bridge.unload_plugin(plugin).unwrap();
}

#[test]
fn cached_cli_pipe_registration_preserves_client_targets() {
    for shared in [false, true] {
        let mut test = TestBridge::new();
        let id = PluginId::new(1);
        let first = ClientId::new(7);
        let second = ClientId::new(8);
        let mut context = test.peer_context(1, 7, "declared");
        if shared {
            context
                .plugin_config
                .initial_userspace_configuration
                .insert("shared", "true");
            test.bridge.shared_plugin_ids.insert(id);
        }
        test.load(context).unwrap();
        if !shared {
            let context = test.peer_context(1, 8, "declared");
            test.load(context).unwrap();
        }
        test.bridge.cache_plugin_events(id);
        let (shutdown, _) = tokio::sync::mpsc::channel(1);
        test.bridge
            .pipe_messages(
                [(first, "first"), (second, "second")]
                    .into_iter()
                    .map(|(client, pipe)| {
                        (
                            Some(id),
                            Some(client),
                            PipeMessage::new(
                                PipeSource::Cli(pipe.into()),
                                "targeted",
                                &None,
                                &None,
                                true,
                            ),
                        )
                    })
                    .collect(),
                shutdown.clone(),
                None,
            )
            .unwrap();
        test.bridge
            .apply_cached_events(vec![id], true, shutdown)
            .unwrap();
        test.settle(id);
        let completions: Vec<_> = test
            .receiver::<PluginInstruction>()
            .try_iter()
            .flat_map(|(instruction, _)| match instruction {
                PluginInstruction::PipeCompleted(completion) => vec![completion],
                _ => vec![],
            })
            .collect();
        assert_eq!(completions.len(), 2);
        for asset in &completions {
            let owner = if shared || asset.callback.as_ref().unwrap().0 == 1 {
                first
            } else {
                second
            };
            assert_eq!(asset.instance_id, test.instance_id(id, owner));
        }
        let mut acknowledgements = test.complete(completions);
        acknowledgements.sort();
        assert_eq!(acknowledgements, ["first", "second"]);
        test.bridge.unload_plugin(id).unwrap();
    }
}

fn pipe_completion(
    plugin: PluginId,
    instance: PluginInstanceId,
    request: PipeRequestId,
    change: PipeStateChange,
) -> PipeCompletion {
    PipeCompletion {
        plugin_id: plugin,
        instance_id: instance,
        changes: HashMap::from([(request, change)]),
        callback: Some((request, Ok(()))),
    }
}

#[test]
fn headless_instance_can_hold_its_pipe_until_async_output_finishes() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let instance = PluginInstanceId::default();
    let request = test.bridge.pending_pipes.begin("pipe");
    test.bridge
        .pending_pipes
        .processing(request, plugin, instance);
    for change in [PipeStateChange::Block, PipeStateChange::NoChange] {
        assert!(test
            .complete(vec![pipe_completion(plugin, instance, request, change)])
            .is_empty());
    }
    assert_eq!(
        test.complete(vec![pipe_completion(
            plugin,
            instance,
            request,
            PipeStateChange::Unblock
        )]),
        ["pipe"]
    );
}

#[test]
fn removing_an_instance_fails_only_its_pipe_holds_and_ignores_late_completions() {
    for source in ["declared", "idle"] {
        let mut test = TestBridge::new();
        let plugin = PluginId::new(1);
        let first = ClientId::new(1);
        let second = ClientId::new(2);
        test.connect(&[first, second]);
        for client in [1, 2] {
            let context = test.peer_context(1, client, source);
            test.load(context).unwrap();
        }
        let old = test.instance_id(plugin, first);
        let peer = test.instance_id(plugin, second);
        let held = test.bridge.pending_pipes.begin("held");
        let fanout = test.bridge.pending_pipes.begin("fanout");
        let healthy = test.bridge.pending_pipes.begin("healthy");
        for (request, instance) in [(held, old), (fanout, old), (fanout, peer), (healthy, peer)] {
            test.bridge
                .pending_pipes
                .processing(request, plugin, instance);
        }
        for (request, instance) in [(held, old), (fanout, old), (fanout, peer), (healthy, peer)] {
            assert!(test
                .complete(vec![pipe_completion(
                    plugin,
                    instance,
                    request,
                    PipeStateChange::Block
                )])
                .is_empty());
        }
        test.bridge.remove_client(first);
        test.settle(plugin);
        assert!(!test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .contains(plugin, first));
        assert!(test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .contains(plugin, second));
        assert_eq!(test.pipe_failures(), ["held"]);
        assert!(test
            .complete(vec![pipe_completion(
                plugin,
                peer,
                fanout,
                PipeStateChange::Unblock
            )])
            .is_empty());
        assert_eq!(test.errors(), ["fanout"]);
        assert_eq!(
            test.complete(vec![pipe_completion(
                plugin,
                peer,
                healthy,
                PipeStateChange::Unblock
            )]),
            ["healthy"]
        );
        assert!(test.retire(plugin, old).is_empty());
        assert!(test
            .complete(vec![pipe_completion(
                plugin,
                old,
                held,
                PipeStateChange::Unblock
            )])
            .is_empty());
        test.bridge.unload_plugin(plugin).unwrap();
    }
}

#[test]
fn steel_host_folder_changes_report_only_the_active_parent_cwd() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let client = ClientId::new(1);
    let source = r#"
(yinz-declare-pane)
(define replies 0)
(define fences 0)
(yinz-register-workers (hash "probe" (lambda (name payload) (yinz-command (hash "SetTimeout" 0)))))
(define (load config)
  (yinz-command (hash "Subscribe" (list "HostFolderChanged" "FailedToChangeHostFolder" "CustomMessage")))
  (yinz-post-worker "probe" "start" ""))
(define (update event)
  (when (hash? event)
    (when (or (hash-contains? event "HostFolderChanged") (hash-contains? event "FailedToChangeHostFolder")) (set! replies (+ replies 1)))
    (when (hash-contains? event "CustomMessage") (set! fences (+ fences 1)))) #t)
(define (render rows cols) (string-append "replies=" (number->string replies) " fences=" (number->string fences)))
"#;
    let context = test.context(1, 1, source);
    test.load(context).unwrap();
    let instructions = test.receiver::<PluginInstruction>();
    let pty = test.receiver::<yinz_bus::pty::PtyInstruction>();
    let worker_generation = loop {
        let (instruction, _) = instructions.recv_timeout(rv::default_timeout()).unwrap();
        if let PluginInstruction::PluginReply(_, _, generation, Event::Timer(_), _) = instruction {
            break generation;
        }
    };
    let parent_generation = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(client))
        .unwrap()
        .lock()
        .unwrap()
        .generation()
        .unwrap();
    let original_cwd = test.bridge.get_plugin_cwd(id, client).unwrap();
    let moved = tempdir().unwrap();
    instructions.try_iter().for_each(drop);
    pty.try_iter().for_each(drop);
    let mut replies = vec![];
    for generation in [worker_generation, parent_generation] {
        test.bridge
            .change_plugin_host_dir(moved.path().to_path_buf(), id, client, Some(generation))
            .unwrap();
        test.settle(id);
        let reply = instructions
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::PluginReply(
                    _,
                    _,
                    reply_generation,
                    event @ Event::HostFolderChanged(_),
                    _,
                ) => {
                    assert_eq!(reply_generation, generation);
                    Some(event)
                },
                _ => None,
            })
            .expect("host folder change must produce a scoped reply");
        replies.push((generation, reply));
        let reports: Vec<_> = pty
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                yinz_bus::pty::PtyInstruction::ReportPluginCwd(plugin, path) => {
                    Some((plugin, path))
                },
                _ => None,
            })
            .collect();
        if generation == worker_generation {
            assert!(
                reports.is_empty(),
                "worker must not report the parent pane's cwd"
            );
            assert_eq!(
                test.bridge.get_plugin_cwd(id, client),
                Some(original_cwd.clone())
            );
        } else {
            assert_eq!(reports, vec![(id, moved.path().to_path_buf())]);
            assert_eq!(
                test.bridge.get_plugin_cwd(id, client),
                Some(moved.path().to_path_buf())
            );
        }
    }
    // Hold the executor so invalidation happens after submission, before validation or mutation.
    let (release, blocked) = std::sync::mpsc::channel();
    test.bridge
        .plugin_executor
        .execute_for_plugin(id, move |_, _, _| {
            blocked.recv_timeout(rv::default_timeout()).unwrap();
        });
    for generation in [worker_generation, parent_generation] {
        test.bridge
            .change_plugin_host_dir(original_cwd.clone(), id, client, Some(generation))
            .unwrap();
    }
    test.bridge
        .plugin_map
        .lock()
        .unwrap()
        .invalidate_generations(id);
    release.send(()).unwrap();
    test.settle(id);
    assert_eq!(
        test.bridge.get_plugin_cwd(id, client),
        Some(moved.path().to_path_buf())
    );
    assert!(instructions.try_iter().next().is_none());
    assert!(pty.try_iter().next().is_none());

    let context = test.context(1, 1, source);
    test.load(context).unwrap();
    let replacement_cwd = test.bridge.get_plugin_cwd(id, client).unwrap();
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    for (generation, reply) in replies {
        test.bridge
            .change_plugin_host_dir(moved.path().to_path_buf(), id, client, Some(generation))
            .unwrap();
        test.bridge
            .plugin_event(id, generation, vec![(client, reply)], shutdown.clone())
            .unwrap();
    }
    test.bridge
        .update_plugins(
            vec![(
                Some(id),
                Some(client),
                Event::CustomMessage("fence".into(), String::new()),
            )],
            shutdown,
        )
        .unwrap();
    test.settle(id);
    assert_eq!(
        test.bridge.get_plugin_cwd(id, client),
        Some(replacement_cwd)
    );
    assert!(pty.try_iter().next().is_none());
    assert!(!instructions.try_iter().any(|(instruction, _)| matches!(
        instruction,
        PluginInstruction::PluginReply(
            _,
            _,
            _,
            Event::HostFolderChanged(_) | Event::FailedToChangeHostFolder(_),
            _
        )
    )));
    let frames: Vec<_> = test
        .receiver::<ScreenInstruction>()
        .try_iter()
        .flat_map(|(instruction, _)| match instruction {
            ScreenInstruction::PluginBytes(assets) => assets,
            _ => vec![],
        })
        .collect();
    assert!(frames
        .iter()
        .any(|asset| String::from_utf8_lossy(&asset.bytes).contains("replies=0 fences=1")));
    test.bridge.unload_plugin(id).unwrap();
}

#[test]
fn attaching_during_startup_keeps_the_queued_plugin_instance() {
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    let id = PluginId::new(test.bridge.next_plugin_id);
    test.bridge.plugin_executor.register_plugin(id);
    let release = test.hold_executor(id);
    let path = yinz_test_support::stage_sdk_peer(test._dirs[0].path(), "idle", "");
    let run = RunPlugin {
        location: RunPluginLocation::File(path),
        ..Default::default()
    };
    test.bridge
        .load_plugin(
            &Some(run),
            None,
            Size::default(),
            None,
            false,
            Some(client),
            shown(),
        )
        .unwrap();
    let (loaded, original) = std::sync::mpsc::channel();
    test.bridge
        .plugin_executor
        .execute_for_plugin(id, move |_, map, _| {
            let plugin = map
                .lock()
                .unwrap()
                .get_running_plugin(id, Some(client))
                .unwrap();
            loaded.send(plugin).unwrap();
        });
    test.bridge.add_client(client).unwrap();
    release.send(()).unwrap();
    let original = original.recv_timeout(rv::default_timeout()).unwrap();
    test.settle(id);
    let attached = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(client))
        .unwrap();
    assert!(Arc::ptr_eq(&original, &attached));
    test.bridge.unload_plugin(id).unwrap();
}

#[test]
fn manifest_bridge_startup_instance_is_cancelled_and_recreated_on_reattach() {
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    let path = yinz_test_support::stage_sdk_peer(
        test._dirs[0].path(),
        "tab-child",
        "pane\npermissions \"ReadApplicationState\"",
    );
    let run =
        yinz_runtime::plugin_location::run_plugin_from_url(&format!("file:{}", path.display()))
            .unwrap();
    // As the plugin thread does for the session's first client before loading anything for it.
    test.bridge.reserve_client(client);
    let (id, _) = test
        .bridge
        .load_plugin(
            &Some(run),
            None,
            Size { rows: 10, cols: 80 },
            None,
            false,
            Some(client),
            shown(),
        )
        .unwrap();
    test.settle(id);
    let original = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(client))
        .unwrap();
    let generation = original.lock().unwrap().generation().unwrap();
    test.bridge.add_client(client).unwrap();
    test.bridge.base_modes.insert(client, InputMode::Locked);
    test.bridge.keybinds.insert(client, Default::default());
    let cancel = test.bridge.client_cancellations.lock().unwrap()[&client].clone();
    assert!(test.bridge.plugin_map.lock().unwrap().contains(id, client));
    test.bridge.remove_client(client);
    assert!(cancel.load(Ordering::Acquire));
    assert!(!test
        .bridge
        .client_cancellations
        .lock()
        .unwrap()
        .contains_key(&client));
    assert!(!test.bridge.base_modes.contains_key(&client));
    assert!(!test.bridge.keybinds.contains_key(&client));
    // contains reads the instance's token without waiting for executor disposal.
    assert!(!test.bridge.plugin_map.lock().unwrap().contains(id, client));
    test.bridge.add_client(client).unwrap();
    test.settle(id);
    assert!(original.lock().unwrap().is_disposed());
    let replacement = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(client))
        .unwrap();
    assert_ne!(
        replacement.lock().unwrap().generation().unwrap(),
        generation
    );
    let fresh_cancel = test.bridge.client_cancellations.lock().unwrap()[&client].clone();
    assert!(!Arc::ptr_eq(&cancel, &fresh_cancel));
    assert!(!fresh_cancel.load(Ordering::Acquire));
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge
        .apply_cached_events(vec![id], false, shutdown.clone())
        .unwrap();
    test.bridge
        .update_plugins(
            vec![(
                Some(id),
                Some(client),
                Event::Key(yinz_types::keys::KeyWithModifier::new(
                    yinz_types::keys::BareKey::Char('x'),
                )),
            )],
            shutdown,
        )
        .unwrap();
    test.settle(id);
    assert!(test.receiver::<ScreenInstruction>().try_iter().any(|(instruction, _)| {
        matches!(instruction, ScreenInstruction::PluginBytes(assets) if assets.iter().any(|asset|
            asset.client_id == client && String::from_utf8_lossy(&asset.bytes).contains("keys=1")))
    }), "the replacement must receive events");
    let scratch = replacement
        .lock()
        .unwrap()
        .env()
        .plugin_own_data_dir
        .clone();
    let events = FileEvents::new(scratch.parent().unwrap());
    drop(original);
    drop(replacement);
    test.bridge.unload_plugin(id).unwrap();
    events.wait("replacement plugin cleanup", || !scratch.exists());
}

#[test]
fn manifest_bridge_pane_events_reach_cli_subscribers_once_even_after_reload() {
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    let all_events = ClientId::new(7);
    let exits_only = ClientId::new(8);
    let unrelated = ClientId::new(9);
    test.bridge.add_client(client).unwrap();
    let path = yinz_test_support::stage_sdk_peer(test._dirs[0].path(), "idle", "");
    let run = RunPlugin {
        location: RunPluginLocation::File(path),
        ..Default::default()
    };
    let (plugin, _) = test
        .bridge
        .load_plugin(
            &Some(run),
            None,
            Size { rows: 5, cols: 20 },
            None,
            false,
            Some(client),
            shown(),
        )
        .unwrap();
    test.wait_for_executor(plugin);
    let generation = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(plugin, Some(client))
        .unwrap()
        .lock()
        .unwrap()
        .generation()
        .unwrap();
    test.bridge
        .subscribe_cli_client_to_events(all_events, vec![]);
    test.bridge.subscribe_cli_client_to_events(
        exits_only,
        vec!["CommandPaneExited".into(), "EditPaneExited".into()],
    );
    test.bridge
        .subscribe_cli_client_to_events(unrelated, vec!["CwdChanged".into()]);
    let terminal = yinz_types::internal_ids::TerminalId::new(3);
    let context = BTreeMap::from([("request".into(), "pane".into())]);
    let events = [
        Event::CommandPaneOpened(terminal, context.clone()),
        Event::CommandPaneReRun(terminal, context.clone()),
        Event::CommandPaneExited(terminal, Some(0), context.clone()),
        Event::EditPaneOpened(terminal, context.clone()),
        Event::EditPaneExited(terminal, Some(1), context),
        Event::ListClients(vec![]),
        Event::CustomMessage("private".into(), "reply".into()),
        Event::InputReceived,
    ];
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    // Forward while the load is pending, then replay the cache without duplicating CLI events.
    assert!(test
        .bridge
        .cached_events_for_pending_plugins
        .contains_key(&plugin));
    test.bridge
        .plugin_event(
            plugin,
            generation,
            events.iter().cloned().map(|e| (client, e)).collect(),
            shutdown.clone(),
        )
        .unwrap();
    test.finish_reload(plugin);
    test.bridge.reload_plugin_with_id(plugin).unwrap();
    test.finish_reload(plugin);
    assert!(!test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .contains_generation(plugin, generation));
    // These lifecycle events still belong on the CLI stream even though their owner is gone.
    test.bridge
        .plugin_event(
            plugin,
            generation,
            events.iter().cloned().map(|e| (client, e)).collect(),
            shutdown,
        )
        .unwrap();
    test.wait_for_executor(plugin);
    let forwarded: Vec<_> = test
        .receiver::<ServerInstruction>()
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ServerInstruction::EventUpdateToClient(client, kind, json) => {
                Some((client, kind, json))
            },
            _ => None,
        })
        .collect();
    for (subscriber, expected) in [
        (all_events, events[..5].iter().collect::<Vec<_>>()),
        (exits_only, vec![&events[2], &events[4]]),
        (unrelated, vec![]),
    ] {
        let expected: Vec<_> = expected
            .iter()
            .map(|event| {
                (
                    EventType::from(*event).to_string(),
                    serde_json::to_string(event).unwrap(),
                )
            })
            .collect();
        let received: Vec<_> = forwarded
            .iter()
            .filter(|(client, _, _)| *client == subscriber)
            .map(|(_, kind, json)| (kind.clone(), json.clone()))
            .collect();
        assert_eq!(received, [expected.clone(), expected].concat());
    }
    let scratch = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(plugin, Some(client))
        .unwrap()
        .lock()
        .unwrap()
        .env()
        .plugin_own_data_dir
        .clone();
    let changes = FileEvents::new(scratch.parent().unwrap());
    test.bridge.unload_plugin(plugin).unwrap();
    changes.wait("plugin scratch cleanup", || !scratch.exists());
}

#[test]
fn steel_tagged_output_batch_renders_once_per_client_and_replays_cached_identities() {
    tagged_output_batch(true);
}
#[test]
fn manifest_bridge_tagged_output_batch() {
    tagged_output_batch(false);
}
fn tagged_output_batch(steel: bool) {
    let mut test = TestBridge::new();
    let first = ClientId::new(1);
    let second = ClientId::new(2);
    test.bridge.add_client(first).unwrap();
    test.bridge.add_client(second).unwrap();
    let path = if steel {
        let path = test._dirs[0].path().join("batch.scm");
        std::fs::write(
            &path,
            r#"
(yinz-declare-pane)
(define chunks '())
(define (load config) (yinz-command (hash "Subscribe" (list "RunCommandOutput"))))
(define (update event)
  (if (and (hash? event) (hash-contains? event "RunCommandOutput"))
    (let ((payload (hash-ref event "RunCommandOutput")))
      (unless (bytevector? (hash-ref payload "data")) (error "expected bytes"))
      (set! chunks (append chunks (list (string-append
        (number->string (hash-ref (yinz-command "GetPluginIds") "client_id")) ":"
        (number->string (bytes-ref (hash-ref payload "data") 0)))))) #t) #f))
(define (render rows cols) (string-join chunks ","))
"#,
        )
        .unwrap();
        path
    } else {
        yinz_test_support::stage_sdk_peer(test._dirs[0].path(), "actor-batch", "pane")
    };
    let mut run =
        yinz_runtime::plugin_location::run_plugin_from_url(&format!("file:{}", path.display()))
            .unwrap();
    run.configuration.insert("shared", "true");
    let (id, _) = test
        .bridge
        .load_plugin(
            &Some(run),
            None,
            Size { rows: 10, cols: 80 },
            None,
            false,
            Some(first),
            shown(),
        )
        .unwrap();
    let instructions = test.receiver::<PluginInstruction>();
    loop {
        let (instruction, _) = instructions.recv_timeout(rv::default_timeout()).unwrap();
        if matches!(instruction, PluginInstruction::ApplyCachedEvents { .. }) {
            break;
        }
    }
    let generation = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin_and_subscriptions(id, first)
        .unwrap()
        .0
        .lock()
        .unwrap()
        .generation()
        .unwrap();
    let output = |byte| Event::RunCommandOutput {
        data: vec![byte],
        stderr: false,
        context: BTreeMap::new(),
    };
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    // Still pending: callbacks must retain the shared instance's acting client.
    test.bridge
        .plugin_event(
            id,
            generation,
            vec![(second, output(1)), (first, output(2))],
            shutdown.clone(),
        )
        .unwrap();
    test.bridge
        .plugin_event(
            id,
            generation + 1,
            vec![(first, output(99))],
            shutdown.clone(),
        )
        .unwrap();
    test.bridge
        .apply_cached_events(vec![id], false, shutdown.clone())
        .unwrap();
    test.settle(id);
    let screen = test.receiver::<ScreenInstruction>();
    screen.try_iter().for_each(drop);
    // This is one controlled bridge batch, so its render count does not depend on
    // how the plugin thread happens to drain concurrently arriving instructions.
    test.bridge
        .plugin_event(
            id,
            generation,
            vec![(first, output(3)), (second, output(4)), (first, output(5))],
            shutdown.clone(),
        )
        .unwrap();
    test.bridge
        .plugin_event(id, generation + 1, vec![(first, output(99))], shutdown)
        .unwrap();
    test.settle(id);
    let mut frames: Vec<_> = screen
        .try_iter()
        .flat_map(|(instruction, _)| match instruction {
            ScreenInstruction::PluginBytes(assets) => assets,
            _ => vec![],
        })
        .collect();
    frames.sort_by_key(|asset| asset.client_id);
    assert_eq!(frames.len(), 2, "one render per connected client");
    assert_eq!(
        frames
            .iter()
            .map(|asset| asset.client_id)
            .collect::<Vec<_>>(),
        [first, second]
    );
    for frame in frames {
        assert!(
            String::from_utf8_lossy(&frame.bytes).contains("2:1,1:2,1:3,2:4,1:5"),
            "{:?}",
            frame.bytes
        );
    }
    let scratch = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(first))
        .unwrap()
        .lock()
        .unwrap()
        .env()
        .plugin_own_data_dir
        .clone();
    let events = FileEvents::new(scratch.parent().unwrap());
    test.bridge.unload_plugin(id).unwrap();
    events.wait("tagged output plugin cleanup", || !scratch.exists());
}

#[test]
fn steel_cli_pipe_render_releases_its_registration_owner_after_a_queued_rekey() {
    cli_pipe_after_queued_rekey(true, "render", false);
}

#[test]
fn steel_cli_pipe_without_render_releases_its_registration_owner_after_a_queued_rekey() {
    cli_pipe_after_queued_rekey(true, "no_render", false);
}

#[test]
fn steel_cli_pipe_error_releases_its_registration_owner_after_a_queued_rekey() {
    cli_pipe_after_queued_rekey(true, "error", false);
}

#[test]
fn cached_steel_cli_pipe_render_releases_its_registration_owner_after_a_queued_rekey() {
    cli_pipe_after_queued_rekey(true, "render", true);
}

#[test]
fn cached_steel_cli_pipe_without_render_releases_its_registration_owner_after_a_queued_rekey() {
    cli_pipe_after_queued_rekey(true, "no_render", true);
}

#[test]
fn cached_steel_cli_pipe_error_releases_its_registration_owner_after_a_queued_rekey() {
    cli_pipe_after_queued_rekey(true, "error", true);
}

#[test]
fn manifest_bridge_cli_pipe_after_queued_rekey() {
    for cached in [false, true] {
        for outcome in ["render", "no_render", "error"] {
            cli_pipe_after_queued_rekey(false, outcome, cached);
        }
    }
}
fn cli_pipe_after_queued_rekey(steel: bool, outcome: &str, cached: bool) {
    let mut test = TestBridge::new();
    let owner = ClientId::new(1);
    let new_owner = ClientId::new(2);
    let acting_client = ClientId::new(3);
    for client in [owner, new_owner, acting_client] {
        test.bridge.add_client(client).unwrap();
    }
    let path = if steel {
        let path = test._dirs[0].path().join("pipe.scm");
        std::fs::write(
        &path,
        r#"
(yinz-declare-pane)
(define (pipe message)
  (unless (and (equal? %async-actor 3) (equal? %async-client 3)) (error "wrong SDK pipe actor"))
  (unless (= (hash-ref (yinz-command "GetPluginIds") "client_id") 3) (error "wrong acting client"))
  (when (equal? (hash-ref message "name") "error") (error "pipe callback failed"))
  (equal? (hash-ref message "name") "render"))
(define (render rows cols) (string-append "rendered for " (number->string (hash-ref (yinz-command "GetPluginIds") "client_id"))))
"#,
    )
    .unwrap();
        path
    } else {
        yinz_test_support::stage_sdk_peer(test._dirs[0].path(), "actor-pipe", "pane")
    };
    let mut run =
        yinz_runtime::plugin_location::run_plugin_from_url(&format!("file:{}", path.display()))
            .unwrap();
    run.configuration.insert("shared", "true");
    let (id, _) = test
        .bridge
        .load_plugin(
            &Some(run),
            None,
            Size { rows: 10, cols: 80 },
            None,
            false,
            Some(owner),
            shown(),
        )
        .unwrap();
    test.settle(id);
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge
        .apply_cached_events(vec![id], false, shutdown.clone())
        .unwrap();
    test.settle(id);
    let screen = test.receiver::<ScreenInstruction>();
    let plugin = test.receiver::<PluginInstruction>();
    // Finish load's render request before observing the pipe's render decision.
    for (instruction, _) in plugin.try_iter() {
        if let PluginInstruction::PluginTick(plugin_id, _, generation) = instruction {
            test.bridge
                .plugin_tick(plugin_id, generation, shutdown.clone());
        }
    }
    test.settle(id);
    screen.try_iter().for_each(drop);

    // Hold the executor so registration must happen after removal queues the rekey,
    // but before the rekey changes the instance's owner.
    let (entered, started) = std::sync::mpsc::sync_channel(1);
    let (release, gate) = std::sync::mpsc::sync_channel(1);
    test.bridge
        .plugin_executor
        .execute_for_plugin(id, move |_, _, _| {
            entered.send(()).unwrap();
            gate.recv_timeout(yinz_test_support::default_timeout())
                .unwrap();
        });
    started.recv_timeout(rv::default_timeout()).unwrap();
    test.bridge.remove_client(owner);
    if cached {
        test.bridge.cache_plugin_events(id);
    }
    let pipe_id = "rekeyed_cli_pipe";
    test.bridge
        .pipe_messages(
            vec![(
                Some(id),
                Some(acting_client),
                PipeMessage {
                    source: PipeSource::Cli(pipe_id.into()),
                    name: outcome.into(),
                    payload: None,
                    args: BTreeMap::new(),
                    is_private: true,
                    pane_id: None,
                },
            )],
            shutdown.clone(),
            None,
        )
        .unwrap();
    if cached {
        assert_eq!(test.bridge.cached_events_for_pending_plugins[&id].len(), 1);
    }
    let instance_id = test.instance_id(id, owner);
    release.send(()).unwrap();
    test.settle(id);
    assert_eq!(
        test.bridge
            .plugin_map
            .lock()
            .unwrap()
            .owner_client_ids_of_plugin_id(id),
        [new_owner],
        "the same loaded instance must finish under its new owner"
    );
    if cached {
        test.bridge
            .apply_cached_events(vec![id], true, shutdown)
            .unwrap();
        test.settle(id);
    }
    let mut completions = vec![];
    let mut errors = vec![];
    for (instruction, _) in plugin.try_iter() {
        match instruction {
            PluginInstruction::PipeCompleted(completion) => completions.push(completion),
            PluginInstruction::PluginFailed { error, .. } => errors.push(error),
            _ => {},
        }
    }
    if outcome == "error" {
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("pipe callback failed"), "{errors:?}");
    } else {
        assert!(errors.is_empty(), "{errors:?}");
    }
    let mut frames: Vec<_> = screen
        .try_iter()
        .flat_map(|(instruction, _)| match instruction {
            ScreenInstruction::PluginBytes(assets) => assets,
            _ => vec![],
        })
        .collect();
    if outcome == "render" {
        assert_eq!(
            completions.len(),
            1,
            "completion must precede screen processing"
        );
        frames.sort_by_key(|asset| asset.client_id);
        assert_eq!(frames.len(), 2);
        for (frame, client) in frames.iter().zip([new_owner, acting_client]) {
            assert_eq!(frame.client_id, client);
            assert!(
                String::from_utf8_lossy(&frame.bytes).contains(&format!("rendered for {client}"))
            );
        }
    } else {
        assert!(frames.is_empty());
    }
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0].instance_id, instance_id);
    let result = test.complete(completions.clone());
    if outcome == "error" {
        assert!(result.is_empty());
        assert_eq!(test.errors(), [pipe_id]);
    } else {
        assert_eq!(result, [pipe_id]);
    }
    assert!(test.complete(completions).is_empty());
    let scratch = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(new_owner))
        .unwrap()
        .lock()
        .unwrap()
        .env()
        .plugin_own_data_dir
        .clone();
    let events = FileEvents::new(scratch.parent().unwrap());
    test.bridge.unload_plugin(id).unwrap();
    events.wait("rekeyed plugin cleanup", || !scratch.exists());
}

fn run_plugin() -> RunPlugin {
    yinz_runtime::plugin_location::run_plugin_from_url("file:/plugins/job.scm")
        .expect("a valid plugin url")
}

fn cancellation_marks(bridge: &PluginBridge) -> Vec<PluginId> {
    let mut marks: Vec<PluginId> = bridge
        .unloaded_while_loading
        .lock()
        .unwrap()
        .iter()
        .copied()
        .collect();
    marks.sort();
    marks
}

#[test]
fn unloading_pending_plugin_stops_animation_before_executor_retirement() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(7);
    test.bridge.plugin_executor.register_plugin(plugin);
    let release = test.hold_executor(plugin);
    test.bridge.loading_plugins.insert((plugin, run_plugin()));

    test.bridge.unload_plugin(plugin).unwrap();

    let stopped = test
        .receiver::<BackgroundJob>()
        .try_iter()
        .any(|(instruction, _)| {
            matches!(instruction, BackgroundJob::StopPluginLoadingAnimation(id) if id == plugin)
        });
    release.send(()).unwrap();
    assert!(
        stopped,
        "a pending load's animation must stop without waiting for executor retirement"
    );
}

#[test]
fn a_stale_steel_failure_does_not_paint_an_error() {
    let mut test = TestBridge::new();
    let plugin_id = PluginId::new(7);
    let screen = test._receivers.iter().find_map(|receiver| {
        receiver.downcast_ref::<channels::Receiver<(ScreenInstruction, yinz_types::diagnostics::ErrorContext)>>()
    }).unwrap();
    let plugin = test._receivers.iter().find_map(|receiver| {
        receiver.downcast_ref::<channels::Receiver<(PluginInstruction, yinz_types::diagnostics::ErrorContext)>>()
    }).unwrap();
    // Drain setup messages; every assertion below observes only failure handling.
    screen.try_iter().for_each(drop);
    plugin.try_iter().for_each(drop);
    // Generation 41 has already left the map. Its queued error must have no effects,
    // even though the plugin id may be reused by a replacement.
    handle_plugin_crash(
        plugin_id,
        Some(41),
        None,
        "old error".to_owned(),
        test.bridge.senders.clone(),
    );
    assert!(
        screen.try_recv().is_err(),
        "Steel failures must wait for generation validation before painting"
    );
    let (
        PluginInstruction::PluginFailed {
            plugin_id,
            generation,
            instance_id,
            error,
            failed_to_load,
            ..
        },
        _,
    ) = plugin.try_recv().unwrap()
    else {
        panic!("expected the failure report");
    };
    assert_eq!(generation, Some(41));
    test.bridge
        .plugin_failed(
            plugin_id,
            None,
            generation,
            instance_id,
            error,
            failed_to_load,
        )
        .unwrap();
    assert!(
        screen.try_recv().is_err(),
        "stale failures must not paint or close the pane"
    );
}

#[test]
fn manifest_bridge_disconnected_failure_does_not_paint_an_error() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let departing = ClientId::new(1);
    let remaining = ClientId::new(2);
    test.connect(&[departing, remaining]);
    for client in [1, 2] {
        let context = test.peer_context(1, client, "idle");
        test.load(context).unwrap();
    }
    let generation = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(plugin, Some(departing))
        .unwrap()
        .lock()
        .unwrap()
        .generation()
        .unwrap();
    let instance = test.instance_id(plugin, departing);
    let screen = test.receiver::<ScreenInstruction>();
    screen.try_iter().for_each(drop);

    // Keep the cancelled attachment in the map until its queued failure is handled.
    let release = test.hold_executor(plugin);
    test.bridge.remove_client(departing);
    test.bridge
        .plugin_failed(
            plugin,
            None,
            Some(generation),
            Some(instance),
            "departed instance failed".into(),
            false,
        )
        .unwrap();
    let painted = screen.try_recv().is_ok();
    release.send(()).unwrap();
    test.settle(plugin);

    assert!(
        !painted,
        "cancelled failures must not paint or close the pane"
    );
    assert!(test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .contains(plugin, remaining));
}

#[test]
fn shutting_down_cancels_a_plugin_that_is_still_loading() {
    let mut test = TestBridge::new();
    test.bridge
        .loading_plugins
        .insert((crate::PluginId::new(7), run_plugin()));

    test.bridge
        .cleanup(std::time::Instant::now() + rv::remaining(std::time::Duration::from_secs(1)));

    assert_eq!(
        cancellation_marks(&test.bridge),
        vec![PluginId::new(7)],
        "the loader must find the plugin cancelled rather than instantiate it after shutdown"
    );
    assert!(test.bridge.loading_plugins.is_empty());
}

#[test]
fn shutting_down_after_screen_exit_cancels_a_plugin_that_is_still_loading() {
    let mut test = TestBridge::new();
    drop(test._receivers.remove(1)); // Disconnect the screen channel.
    test.bridge
        .loading_plugins
        .insert((crate::PluginId::new(7), run_plugin()));

    test.bridge
        .cleanup(std::time::Instant::now() + rv::remaining(std::time::Duration::from_secs(1)));

    assert_eq!(cancellation_marks(&test.bridge), vec![PluginId::new(7)]);
    assert!(test.bridge.loading_plugins.is_empty());
}

#[test]
fn a_plugin_whose_load_failed_leaves_no_cancellation_mark() {
    let mut test = TestBridge::new();
    test.bridge
        .loading_plugins
        .insert((crate::PluginId::new(7), run_plugin()));

    test.bridge
        .plugin_failed(
            crate::PluginId::new(7),
            None,
            None,
            None,
            "no such file".to_owned(),
            true,
        )
        .unwrap();

    assert!(
        cancellation_marks(&test.bridge).is_empty(),
        "the loader already ran and gave up: a mark here would never be consumed"
    );
    assert!(test.bridge.loading_plugins.is_empty());
}

/// Observe filesystem state with bounded waits, including cleanup on executor/worker threads.
struct FileEvents {
    _watcher: RecommendedWatcher,
    changes: yinz_test_support::Watched<usize>,
}

impl FileEvents {
    fn new(path: &std::path::Path) -> Self {
        use notify_debouncer_full::notify::{self, Watcher};
        let changes = yinz_test_support::Watched::new(0);
        let observed = changes.clone();
        let mut watcher = notify::recommended_watcher(move |_| *observed.lock() += 1).unwrap();
        watcher
            .watch(path, notify::RecursiveMode::Recursive)
            .unwrap();
        Self {
            _watcher: watcher,
            changes,
        }
    }

    fn wait(&self, what: &str, predicate: impl Fn() -> bool) {
        self.changes
            .wait_until(what, rv::remaining(Duration::from_secs(30)), |_| {
                predicate().then_some(())
            });
    }
}

impl TestBridge {
    /// Record `plugin` as owning a pane, as the prepare step does for a declared plugin.
    fn owns_pane(&self, plugin: PluginId) {
        let mut panes = self.bridge.panes.lock().unwrap();
        panes.request(plugin, 0, shown());
        let _ = panes.declare(plugin, 0, true);
    }

    fn context(&mut self, id: u32, client: u32, source: &str) -> LoadingContext {
        self.attachment_context(id, ClientId::new(client), source)
    }

    fn attachment_context(&mut self, id: u32, client_id: ClientId, source: &str) -> LoadingContext {
        let path = self._dirs[0].path().join(format!("{id}.scm"));
        std::fs::write(&path, source).unwrap();
        let config = PluginConfig::from_run_plugin(&RunPlugin {
            location: RunPluginLocation::File(path),
            ..Default::default()
        })
        .unwrap();
        // The declaration the prepare step would have recorded; these loads skip that step.
        let declared = yinz_steel::manifest::pane_declaration(source)
            .is_ok_and(|declaration| declaration.applies(&BTreeMap::new()));
        self.selected_context(id, client_id, config, declared)
    }

    fn peer_context(&mut self, id: u32, client: u32, mode: &str) -> LoadingContext {
        self.attachment_peer(id, ClientId::new(client), mode)
    }

    fn attachment_peer(&mut self, id: u32, client_id: ClientId, mode: &str) -> LoadingContext {
        let root = self._dirs[0].path().join(format!("peer-{id}"));
        let declared = matches!(
            mode,
            "mode"
                | "theme"
                | "cwd"
                | "commands"
                | "ready"
                | "declared"
                | "size"
                | "ordered"
                | "blocked-close"
                | "events"
                | "bindings"
        );
        let directory = root.join(mode);
        if !directory.exists() {
            std::fs::create_dir_all(&root).unwrap();
            let declarations = match mode {
                "ready" | "size" | "events" | "bindings" => "pane",
                "theme" => "pane\npermissions \"ReadApplicationState\"",
                "commands" => "pane\nworkers \"test\"",
                "mode" => "pane\npermissions \"ReadApplicationState\" \"RunActionsAsUser\"",
                "cwd" => "pane\npermissions \"ReadFiles\"",
                "declared" | "ordered" => "pane\npermissions \"ReadCliPipes\"",
                "subscriptions" | "both" => "permissions \"ReadApplicationState\"",
                "scratch" | "poison" => "permissions \"ReadFiles\" \"WriteFiles\"",
                "blocked-close" => {
                    "pane\npermissions \"ReadFiles\" \"WriteFiles\" \"ChangeApplicationState\""
                },
                "layout-import" => r#"permissions "ChangeApplicationState" "ReadApplicationState""#,
                "owned" | "hold" | "recipient" => "permissions \"ReadCliPipes\"",
                "reports" => "permissions \"ReadPaneContents\"",
                "pane-events" => "permissions \"ReadApplicationState\"",
                _ => "",
            };
            yinz_test_support::stage_sdk_peer(&root, mode, declarations);
        }
        let run = RunPlugin {
            location: RunPluginLocation::File(directory),
            ..Default::default()
        };
        let config = self.bridge.select_plugin(&run).unwrap();
        self.selected_context(id, client_id, config, declared)
    }

    fn selected_context(
        &mut self,
        id: u32,
        client_id: ClientId,
        config: PluginConfig,
        declared: bool,
    ) -> LoadingContext {
        let plugin_id = PluginId::new(id);
        self.bridge.cancel_token(plugin_id);
        self.bridge.plugin_executor.register_plugin(plugin_id);
        {
            let mut panes = self.bridge.panes.lock().unwrap();
            panes.request(plugin_id, 0, shown());
            let _ = panes.declare(plugin_id, 0, declared);
        }
        let mut context = LoadingContext::new(
            &self.bridge,
            None,
            config,
            plugin_id,
            client_id,
            None,
            Size { rows: 5, cols: 20 },
        )
        .unwrap();
        context.plugin_own_cache_dir = self._dirs[0].path().join(format!("cache-{id}"));
        context
    }

    fn load(&self, context: LoadingContext) -> Result<()> {
        let done = yinz_test_support::Watched::new(None);
        let observed = done.clone();
        self.bridge.plugin_executor.execute_for_plugin_tagged(
            context.plugin_id,
            "fixture load",
            false,
            move |senders, plugin_map, connected_clients| {
                let result = PluginLoader::new(context, senders, plugin_map, connected_clients)
                    .without_connected_clients()
                    .start_plugin();
                *observed.lock() = Some(result);
            },
        );
        done.wait_until(
            "fixture load",
            rv::remaining(Duration::from_secs(30)),
            |result| result.as_ref().map(|_| ()),
        );

        done.lock().take().unwrap()
    }

    fn wait_for_executor(&self, plugin_id: PluginId) {
        let done = yinz_test_support::Watched::new(false);
        let observed = done.clone();
        self.bridge.plugin_executor.execute_for_plugin_tagged(
            plugin_id,
            "completion barrier",
            false,
            move |_, _, _| *observed.lock() = true,
        );
        done.wait_until(
            "executor completion",
            rv::remaining(Duration::from_secs(30)),
            |done| done.then_some(()),
        );
    }

    fn finish_reload(&mut self, plugin_id: PluginId) {
        self.wait_for_executor(plugin_id);
        // This harness has no plugin thread to handle the loader's ApplyCachedEvents message.
        let (shutdown_sender, _receiver) = tokio::sync::mpsc::channel(1);
        self.bridge
            .apply_cached_events(vec![plugin_id], false, shutdown_sender)
            .unwrap();
        self.wait_for_executor(plugin_id);
    }

    fn finish_failed_reload(&mut self, plugin: PluginId) {
        let instructions = self.receiver::<PluginInstruction>();
        let deadline = std::time::Instant::now() + rv::default_timeout();
        loop {
            let (instruction, _) = instructions
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                .unwrap();
            if let PluginInstruction::ManifestPrepared(ticket) = instruction {
                self.bridge.manifest_prepared(ticket).unwrap();
                continue;
            }
            if let PluginInstruction::PluginFailed {
                plugin_id,
                load_id,
                generation,
                instance_id,
                error,
                failed_to_load: true,
                ..
            } = instruction
            {
                assert_eq!(plugin_id, plugin);
                self.bridge
                    .plugin_failed(plugin_id, load_id, generation, instance_id, error, true)
                    .unwrap();
                break;
            }
        }
        self.wait_for_executor(plugin);
        assert!(self.bridge.loading_plugins.is_empty());
        assert!(!self
            .bridge
            .cached_events_for_pending_plugins
            .contains_key(&plugin));
    }
}

#[test]
fn temporary_data_lasts_through_before_close_and_cache_survives_shutdown() {
    let witness;
    {
        let mut test = TestBridge::new();
        witness = test.witness();
        let root = test.bridge.temporary_root.path().to_path_buf();
        let events = FileEvents::new(root.parent().unwrap());
        let one = test.peer_context(1, 1, "scratch");
        let one_path = one.plugin_own_data_dir.clone();
        let cache = one.plugin_own_cache_dir.clone();
        std::fs::write(one_path.join("value"), "saved by BeforeClose").unwrap();
        test.load(one).unwrap();
        let two = test.peer_context(2, 1, "idle");
        let two_path = two.plugin_own_data_dir.clone();
        test.load(two).unwrap();
        test.bridge.unload_plugin(PluginId::new(1)).unwrap();
        events.wait("first plugin scratch cleanup", || !one_path.exists());
        assert!(two_path.exists());
        assert_eq!(
            std::fs::read_to_string(cache.join("saved")).unwrap(),
            "saved by BeforeClose"
        );
        test.bridge
            .cleanup(Instant::now() + rv::remaining(Duration::from_secs(1)));
        events.wait("final plugin scratch cleanup", || !two_path.exists());
        test.bridge
            .wait_for_cleanup(Instant::now() + rv::remaining(Duration::from_secs(1)));
        assert!(!root.exists());
        assert!(cache.join("saved").exists());
    }
    let r = witness.snapshot();
    r.clean();
    r.id("disposer");
    assert!(r.has("map dropped"));
}

#[test]
fn reload_retains_temporary_data_and_old_users_cannot_remove_it() {
    let mut test = TestBridge::new();
    test.connect(&[ClientId::new(1)]);
    let context = test.peer_context(1, 1, "scratch");
    let path = context.plugin_own_data_dir.clone();
    let events = FileEvents::new(path.parent().unwrap());
    std::fs::write(path.join("value"), "reload state").unwrap();
    test.load(context).unwrap();
    test.connect(&[ClientId::new(1), ClientId::new(2)]);
    let secondary = test.peer_context(1, 2, "scratch");
    let secondary_path = secondary.plugin_own_data_dir.clone();
    std::fs::write(secondary_path.join("value"), "other client").unwrap();
    test.load(secondary).unwrap();
    test.bridge.reload_plugin_with_id(PluginId::new(1)).unwrap();
    test.finish_reload(PluginId::new(1));
    events.wait("secondary reload data cleanup", || !secondary_path.exists());
    assert_eq!(
        std::fs::read_to_string(path.join("closed")).unwrap(),
        "reload state"
    );
    let map = test.bridge.plugin_map.lock().unwrap();
    let (plugin, _) = map
        .get_running_plugin_and_subscriptions(PluginId::new(1), ClientId::new(1))
        .unwrap();
    assert_eq!(plugin.lock().unwrap().env().plugin_own_data_dir, path);
    drop(plugin);
    drop(map);
    test.bridge.unload_plugin(PluginId::new(1)).unwrap();
    events.wait("reloaded instance cleanup", || !path.exists());
}

#[test]
fn overlapping_reloads_retain_data_until_success_failure_or_unload() {
    for outcome in ["success", "failure", "unload"] {
        let mut test = TestBridge::new();
        let id = PluginId::new(1);
        let client = ClientId::new(1);
        test.bridge.add_client(client).unwrap();
        // Declared, so the failed replacement paints into the plugin's pane.
        let context = test.peer_context(1, 1, "blocked-close");
        let path = context.plugin_own_data_dir.clone();
        let script = context.plugin_config.path.join("plugin.kdl");
        let declared = std::fs::read_to_string(&script)
            .unwrap()
            .replace("blocked-close", "scratch-pane");
        let events = FileEvents::new(path.parent().unwrap());
        std::fs::write(path.join("value"), "retained across overlapping reloads").unwrap();
        test.load(context).unwrap();
        // Only the original instance blocks in BeforeClose; replacements use the normal hook.
        std::fs::write(&script, &declared).unwrap();
        test.bridge.reload_plugin_with_id(id).unwrap();
        let response = loop {
            if let ScreenInstruction::PaneTabs { response, .. } = test
                .receiver::<ScreenInstruction>()
                .recv_timeout(rv::default_timeout())
                .unwrap()
                .0
            {
                break response;
            }
        };
        // The prepare step reads the source the replacement evaluates, so a failing one is
        // written before the second reload.
        if outcome == "failure" {
            fail_load(&script, true);
        }
        test.bridge.reload_plugin_with_id(id).unwrap();
        if outcome == "unload" {
            test.bridge.unload_plugin(id).unwrap();
        }
        // Queue the barrier while the executor is still registered, including the unload case.
        let finished = yinz_test_support::Watched::new(false);
        let done = finished.clone();
        assert!(test.bridge.plugin_executor.execute_for_plugin_tagged(
            id,
            "overlapping reload completion",
            false,
            move |_, _, _| *done.lock() = true,
        ));
        response.send(Ok(None)).unwrap();
        finished.wait_until(
            "overlapping reload completion",
            rv::default_timeout(),
            |done| done.then_some(()),
        );
        let mut failed = false;
        for (instruction, _) in test.receiver::<PluginInstruction>().try_iter() {
            if let PluginInstruction::PluginFailed {
                plugin_id,
                load_id,
                generation,
                instance_id,
                error,
                failed_to_load,
                ..
            } = instruction
            {
                assert!(test.bridge.load_is_current(id, load_id.unwrap()));
                assert!(error.contains("replacement failed"), "{error}");
                failed = true;
                test.bridge
                    .plugin_failed(
                        plugin_id,
                        load_id,
                        generation,
                        instance_id,
                        error,
                        failed_to_load,
                    )
                    .unwrap();
            }
        }
        assert_eq!(failed, outcome == "failure");
        assert!(test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .reload_data_dirs
            .is_empty());
        assert_eq!(
            test.receiver::<ScreenInstruction>().try_iter().any(|(instruction, _)| {
                matches!(instruction, ScreenInstruction::UpdatePluginLoadingStage(_, indication) if indication.is_error())
            }),
            outcome == "failure",
        );
        if outcome == "success" {
            test.finish_reload(id);
            for name in ["value", "closed"] {
                assert_eq!(
                    std::fs::read_to_string(path.join(name)).unwrap(),
                    "retained across overlapping reloads"
                );
            }
            let plugin = test
                .bridge
                .plugin_map
                .lock()
                .unwrap()
                .get_running_plugin(id, Some(client))
                .unwrap();
            assert_eq!(plugin.lock().unwrap().env().plugin_own_data_dir, path);
            drop(plugin);
            test.bridge.unload_plugin(id).unwrap();
        }
        events.wait("overlapping reload data cleanup", || !path.exists());
    }
}

const RECOVERABLE_SCHEME: &str = r#"
(yinz-declare-pane)
(define (load config) (void))
(define (update event) #f)
(define (pipe message) #f)
(define (render rows cols) "")
"#;

#[test]
fn resizing_after_the_screen_exits_keeps_the_executor_and_plugin_usable() {
    let mut test = TestBridge::new();
    let plugin_id = PluginId::new(1);
    let client_id = ClientId::new(1);
    let context = test.peer_context(1, 1, "declared");
    let scratch = context.plugin_own_data_dir.clone();
    let events = FileEvents::new(scratch.parent().unwrap());
    test.load(context).unwrap();
    test.settle(plugin_id);

    // Simulate shutdown after the screen receiver exits but before queued plugin
    // resizes drain. Keep the other channels alive so the failed publication is real.
    test._receivers.retain(|receiver| {
        !receiver
            .is::<channels::Receiver<(ScreenInstruction, yinz_types::diagnostics::ErrorContext)>>()
    });
    let (shutdown, _receiver) = tokio::sync::mpsc::channel(1);
    test.bridge
        .resize_plugin(plugin_id, 31, 9, shutdown)
        .unwrap();
    test.settle(plugin_id);

    let plugin = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(plugin_id, Some(client_id))
        .unwrap();
    assert_eq!(
        {
            let plugin = plugin.lock().unwrap();
            (plugin.columns, plugin.rows)
        },
        (31, 9)
    );
    drop(plugin);
    test.bridge.unload_plugin(plugin_id).unwrap();
    events.wait("resized plugin cleanup", || !scratch.exists());
}

fn assert_reload_recovers(absolute: bool, by_url: bool) {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let owner = ClientId::new(7);
    let good = RECOVERABLE_SCHEME;
    let bad = "(yinz-declare-pane) (define (load config) (error \"load failed\"))".to_owned();
    let mut context = test.context(1, 1, good);
    let source = context.plugin_config.path.with_extension("scm");
    std::fs::write(&source, good).unwrap();
    context.plugin_config.path = source.clone();
    context.plugin_config.location = RunPluginLocation::File(source.clone());
    if !absolute {
        // A relative Scheme URL resolves through the user's plugin folder. Recovery must also
        // recognize the full source path after the instance that resolved it has gone.
        let named = test._dirs[0].path().join("missing/1.scm");
        context.plugin_config.path = named.clone();
        context.plugin_config.location = RunPluginLocation::File(named);
        context.plugin_config.relative_path = Some(PathBuf::from("1.scm"));
        context.user_plugin_dir = Some(test._dirs[0].path().to_path_buf());
        test.bridge.user_plugin_dir = context.user_plugin_dir.clone();
    }
    context.plugin_config.initial_userspace_configuration = PluginUserConfiguration::new(
        BTreeMap::from([("setting".to_owned(), "preserved".to_owned())]),
    );
    let mut config = context.plugin_config.clone();
    let cache = crate::test_env::test_paths()
        .cache_dir()
        .to_path_buf()
        .join(yinz_runtime::plugin_location::location_url(&config.location).to_string())
        .join("plugin_cache");
    context.plugin_own_cache_dir = cache.clone();
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("saved"), "persistent state").unwrap();
    let scratch = context.plugin_own_data_dir.clone();
    let events = FileEvents::new(scratch.parent().unwrap());
    test.load(context).unwrap();
    let cwd = test._dirs[0].path().to_path_buf();
    let weak = {
        let mut map = test.bridge.plugin_map.lock().unwrap();
        assert!(map.rekey_client(id, ClientId::new(1), owner));
        let plugin = map.get_running_plugin(id, Some(owner)).unwrap();
        let mut running = plugin.lock().unwrap();
        // Live values must win over the original insertion snapshot - the size included,
        // asked and not yet drawn.
        running.resize.request(13, 37);
        running.env_mut().plugin_cwd = cwd.clone();
        running.env_mut().tab_index = Some(TabId::new(4));
        Arc::downgrade(&plugin)
    };
    assert!(test.bridge.connected_clients.lock().unwrap().is_empty());
    for _ in 0..2 {
        let scratch = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(id, None)
            .unwrap()
            .lock()
            .unwrap()
            .env()
            .plugin_own_data_dir
            .clone();
        std::fs::write(&source, &bad).unwrap();
        test.bridge.reload_plugin_with_id(id).unwrap();
        test.finish_reload(id);
        assert!(weak.upgrade().is_none());
        events.wait("failed runtime and workers release /data", || {
            !scratch.exists()
        });
        assert!(test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(id, None)
            .is_none());
        assert_eq!(
            test.bridge.plugin_config_of_plugin_id(id),
            Some(config.clone())
        );
        assert_eq!(test.bridge.size_of_plugin_id(id), Some((13, 37)));
        assert_eq!(test.bridge.cwd_of_plugin_id(id), Some(cwd.clone()));
        assert_eq!(test.bridge.tab_index_of_plugin_id(id), Some(TabId::new(4)));
        let location = RunPluginLocation::File(source.clone());
        assert_eq!(
            test.bridge
                .all_plugin_ids_for_plugin_location(&location, &PluginUserConfiguration::default())
                .unwrap(),
            vec![id]
        );
        assert!(test
            .bridge
            .all_plugin_ids_for_plugin_location(
                &location,
                &PluginUserConfiguration::new(BTreeMap::from([(
                    "setting".to_owned(),
                    "different".to_owned()
                )]))
            )
            .is_err());
        std::fs::write(&source, good).unwrap();
        if by_url {
            test.bridge
                .reload_plugin(&RunPlugin {
                    location,
                    ..Default::default()
                })
                .unwrap();
        } else {
            test.bridge.reload_plugin_with_id(id).unwrap();
        }
        test.finish_reload(id);
        let map = test.bridge.plugin_map.lock().unwrap();
        assert_eq!(map.all_plugin_ids(), vec![(id, owner)]);
        let plugin = map.get_running_plugin(id, Some(owner)).unwrap();
        let running = plugin.lock().unwrap();
        assert_ne!(running.env().plugin_own_data_dir, scratch);
        assert!(running.env().plugin_own_data_dir.exists());
        assert_eq!(running.env().plugin_own_cache_dir, cache);
        assert_eq!(
            std::fs::read_to_string(cache.join("saved")).unwrap(),
            "persistent state"
        );
        config.location = RunPluginLocation::File(
            config
                .path
                .canonicalize()
                .unwrap_or_else(|_| config.path.clone()),
        );
        assert_eq!(
            running.env().resolved_source_path,
            Some(source.canonicalize().unwrap())
        );
        assert_eq!(running.env().plugin_config, config);
        assert_eq!(map.plugin_config_of_plugin_id(id), Some(config.clone()));
        assert_eq!(
            map.run_plugin_of_plugin_id(id).unwrap().location,
            config.location
        );
        assert_eq!((running.rows, running.columns), (13, 37));
        assert_eq!(running.env().plugin_cwd, cwd);
        assert_eq!(running.env().tab_index, Some(TabId::new(4)));
    }
    assert!(!scratch.exists());
    test.bridge.unload_plugin(id).unwrap();
    assert!(test.bridge.run_plugin_of_plugin_id(id).is_none());
    assert!(test.bridge.plugin_config_of_plugin_id(id).is_none());
    assert!(test
        .bridge
        .all_plugin_ids_for_plugin_location(
            &RunPluginLocation::File(source),
            &PluginUserConfiguration::default()
        )
        .is_err());
}

#[test]
fn deferred_url_reload_recovers_after_load_failure() {
    for mode in ["declared", "recipient"] {
        let mut test = TestBridge::new();
        let id = PluginId::new(1);
        let context = test.peer_context(1, 1, mode);
        let source = context.plugin_config.path.join("plugin.kdl");
        let good = std::fs::read(&source).unwrap();
        test.load(context).unwrap();
        let run = test.bridge.run_plugin_of_plugin_id(id).unwrap();
        fail_load(&source, mode == "declared");
        test.bridge.reload_plugin_with_id(id).unwrap();
        test.wait_for_executor(id);
        let old_load = test.bridge.load_ids[&id];
        let instructions: Vec<_> = test.receiver::<PluginInstruction>().try_iter().collect();

        // The loader has failed, but its notification has not cleared the loading association.
        test.bridge.reload_plugin(&run).unwrap();
        assert!(test.bridge.pending_plugin_reloads.contains(&run));
        assert_eq!(test.bridge.load_ids[&id], old_load);
        assert!(test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(id, None)
            .is_none());
        std::fs::write(&source, good).unwrap();
        let release = test.hold_executor(id);
        let mut failure_received = false;
        let mut trailing_events_received = false;
        let (shutdown, _) = tokio::sync::mpsc::channel(1);
        for (instruction, _) in instructions {
            match instruction {
                PluginInstruction::PluginFailed {
                    plugin_id,
                    load_id,
                    generation,
                    instance_id,
                    error,
                    failed_to_load,
                    ..
                } => {
                    assert_eq!(plugin_id, id);
                    assert_eq!(load_id, Some(old_load));
                    assert!(failed_to_load);
                    test.bridge
                        .plugin_failed(
                            plugin_id,
                            load_id,
                            generation,
                            instance_id,
                            error,
                            failed_to_load,
                        )
                        .unwrap();
                    failure_received = true;
                    assert_ne!(test.bridge.load_ids[&id], old_load);
                    assert!(!test.bridge.pending_plugin_reloads.contains(&run));
                    test.pipe(id, "replacement");
                },
                PluginInstruction::ApplyCachedEvents {
                    load_id,
                    plugin_ids,
                    done_receiving_permissions,
                } => {
                    assert!(failure_received);
                    assert_eq!(load_id, old_load);
                    trailing_events_received = true;
                    test.bridge
                        .apply_cached_events_for_load(
                            load_id,
                            plugin_ids,
                            done_receiving_permissions,
                            shutdown.clone(),
                        )
                        .unwrap();
                    assert_eq!(test.bridge.run_plugin_of_loading_plugin_id(id), Some(&run));
                    assert_eq!(test.bridge.cached_events_for_pending_plugins[&id].len(), 1);
                    assert!(test
                        .bridge
                        .cached_resizes_for_pending_plugins
                        .contains_key(&id));
                    assert!(test.pipe_acknowledgements().is_empty());
                },
                _ => {},
            }
        }
        assert!(failure_received);
        assert!(trailing_events_received);
        release.send(()).unwrap();
        test.finish_reload(id);
        assert!(test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(id, None)
            .is_some());
        assert!(test.bridge.loading_plugins.is_empty());
        assert_eq!(test.pipe_acknowledgements(), ["replacement"]);
        test.bridge.unload_plugin(id).unwrap();
    }
}

#[test]
fn steel_reload_recovers_by_id_after_load_failure() {
    assert_reload_recovers(false, false);
}

#[test]
fn steel_reload_recovers_by_url_after_load_failure() {
    assert_reload_recovers(false, true);
}

#[test]
fn steel_absolute_reload_recovers_by_id_after_load_failure() {
    assert_reload_recovers(true, false);
}

#[test]
fn steel_absolute_reload_recovers_by_url_after_load_failure() {
    assert_reload_recovers(true, true);
}

#[test]
fn removing_an_instance_retains_latest_values_and_url_lookup_deduplicates_ids() {
    let mut test = TestBridge::new();
    let one = test.peer_context(1, 1, "idle");
    let root = one.plugin_config.local_manifest().unwrap().root.clone();
    let location = one.plugin_config.location.clone();
    test.load(one).unwrap();
    let two = test.peer_context(1, 2, "idle");
    test.load(two).unwrap();
    let id = PluginId::new(1);
    let mut map = test.bridge.plugin_map.lock().unwrap();
    assert_eq!(
        map.manifest_ids(&root, &PluginUserConfiguration::default())
            .unwrap(),
        vec![id]
    );
    let destinations = &map.clone_plugin_assets()[&location][&PluginUserConfiguration::default()];
    assert!(destinations.contains(&(id, ClientId::new(1))));
    assert!(destinations.contains(&(id, ClientId::new(2))));
    drop(map.remove_instance(id, ClientId::new(1)));
    let plugin = map.get_running_plugin(id, None).unwrap();
    let weak = Arc::downgrade(&plugin);
    {
        let mut running = plugin.lock().unwrap();
        // Asked and not yet drawn, as a resize is while it waits behind a busy render: the
        // drawn size is still the old one.
        running.resize.request(17, 42);
        assert_ne!((running.rows, running.columns), (17, 42));
        running.env_mut().plugin_cwd = PathBuf::from("/changed");
        running.env_mut().tab_index = Some(TabId::new(9));
    }
    drop(plugin);
    drop(map.remove_instance(id, ClientId::new(2)));
    assert!(weak.upgrade().is_none());
    let retained = map.reload_metadata(id).unwrap();
    assert_eq!(retained.size, (17, 42));
    assert_eq!(retained.cwd, PathBuf::from("/changed"));
    assert_eq!(retained.tab_index, Some(TabId::new(9)));
    assert_eq!(retained.owner_client_id, ClientId::new(2));
    map.remove_plugins(id);
    assert!(map.reload_metadata(id).is_none());
}

#[test]
fn steel_failed_loads_release_temporary_data() {
    let mut test = TestBridge::new();
    for source in ["(define", "(define (load config) (error \"load failed\"))"] {
        let context = test.context(1, 1, source);
        let path = context.plugin_own_data_dir.clone();
        assert!(test.load(context).is_err());
        assert!(!path.exists());
    }
}

#[test]
fn manifest_bridge_failed_load_and_cancelled_context_release_temporary_data() {
    let mut test = TestBridge::new();
    let context = test.peer_context(3, 1, "load-error");
    let path = context.plugin_own_data_dir.clone();
    let error = test.load(context).unwrap_err();
    assert!(format!("{error:#}").contains("failed load"), "{error:#}");
    assert!(!path.exists());
    let context = test.peer_context(2, 1, "idle");
    let path = context.plugin_own_data_dir.clone();
    drop(context); // A queued load cancelled before instantiation.
    assert!(!path.exists());
}

/// Moves the bridge's temporary root aside, so preparing a plugin's /data fails as it does when
/// the cache directory is removed or the disk is full. Dropping it puts the root back.
struct HiddenTemporaryRoot {
    root: PathBuf,
    hidden: PathBuf,
}

impl HiddenTemporaryRoot {
    fn new(test: &TestBridge) -> Self {
        let root = test.bridge.temporary_root.path().to_path_buf();
        let hidden = root.with_extension("hidden");
        std::fs::rename(&root, &hidden).unwrap();
        HiddenTemporaryRoot { root, hidden }
    }
}

impl Drop for HiddenTemporaryRoot {
    fn drop(&mut self) {
        std::fs::rename(&self.hidden, &self.root).unwrap();
    }
}

fn assert_failed_to_prepare(test: &TestBridge, plugin: PluginId) {
    assert!(
        !test
            .bridge
            .loading_plugins
            .iter()
            .any(|(id, _)| *id == plugin),
        "plugin {plugin} is not left loading"
    );
    assert!(
        test.bridge.latest_plugin_errors[&plugin].contains("failed to create plugin /data"),
        "plugin {plugin} reports why it did not load"
    );
}

#[test]
fn reload_whose_data_cannot_be_prepared_fails_the_load_and_can_be_retried() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let client = ClientId::new(1);
    test.connect(&[client]);
    let context = test.peer_context(1, 1, "idle");
    test.load(context).unwrap();
    let original = test.instance_id(plugin, client);

    let hidden = HiddenTemporaryRoot::new(&test);
    test.bridge.reload_plugin_with_id(plugin).unwrap();
    test.finish_failed_reload(plugin);
    assert_failed_to_prepare(&test, plugin);
    assert!(!test
        .bridge
        .cached_events_for_pending_plugins
        .contains_key(&plugin));

    drop(hidden);
    test.bridge.reload_plugin_with_id(plugin).unwrap();
    test.finish_reload(plugin);
    assert!(test.bridge.loading_plugins.is_empty());
    assert!(!test.bridge.latest_plugin_errors.contains_key(&plugin));
    assert_ne!(test.instance_id(plugin, client), original);
}

#[test]
fn first_load_whose_data_cannot_be_prepared_is_not_left_loading() {
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    let path = yinz_test_support::stage_sdk_peer(test._dirs[0].path(), "ready", "pane");
    let run = RunPlugin {
        location: RunPluginLocation::File(path),
        ..Default::default()
    };
    let plugin = test.bridge.next_plugin_id();

    let _hidden = HiddenTemporaryRoot::new(&test);
    let error = test
        .bridge
        .load_plugin(
            &Some(run),
            None,
            Size::default(),
            None,
            false,
            Some(client),
            shown(),
        )
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("failed to create plugin /data"),
        "{error:#}"
    );
    // A pipe or a reload by URL must not find a load that will never run.
    assert_failed_to_prepare(&test, plugin);
    assert!(!test
        .bridge
        .cached_events_for_pending_plugins
        .contains_key(&plugin));
}

#[test]
fn attachment_reports_headless_recovery_only_with_an_available_instance() {
    for outcome in ["recovered", "failed", "cancelled"] {
        let mut test = TestBridge::new();
        let plugin = PluginId::new(1);
        let first = ClientId::new(1);
        let joining = ClientId::new(2);
        test.bridge.add_client(first).unwrap();
        let context = test.peer_context(1, 1, "crash");
        let source = context.plugin_config.path.join("fail");
        test.load(context).unwrap();
        assert!(!test.bridge.plugin_is_shared(&plugin));
        assert_eq!(
            test.bridge.panes.lock().unwrap().surface(plugin),
            Some(Surface::Headless)
        );
        let instance = test.instance_id(plugin, first);
        test.pipe(plugin, "crash");
        test.settle(plugin);
        assert_eq!(test.pipe_failures(), ["crash"]);
        test.bridge
            .plugin_failed(plugin, None, None, Some(instance), "crashed".into(), false)
            .unwrap();
        test.wait_for_executor(plugin);
        let screen = test.receiver::<ScreenInstruction>();
        assert!(screen.try_iter().any(|(instruction, _)| {
            matches!(instruction, ScreenInstruction::PluginFailed(id) if id == plugin)
        }));
        assert!(!test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .has_available_instance(plugin));
        screen.try_iter().for_each(drop);

        if outcome == "failed" {
            std::fs::write(source, "").unwrap();
        }
        let release = test.hold_executor(plugin);
        test.bridge.add_client(joining).unwrap();
        if outcome == "cancelled" {
            test.bridge.remove_client(joining);
        }
        release.send(()).unwrap();
        test.wait_for_executor(plugin);

        let recovered = outcome == "recovered";
        let map = test.bridge.plugin_map.lock().unwrap();
        assert_eq!(map.has_available_instance(plugin), recovered, "{outcome}");
        assert_eq!(map.contains(plugin, joining), recovered, "{outcome}");
        drop(map);
        let instructions: Vec<_> = screen
            .try_iter()
            .map(|(instruction, _)| instruction)
            .collect();
        let recoveries: Vec<_> = instructions
            .iter()
            .filter_map(|instruction| match instruction {
                ScreenInstruction::PluginRecovered(id) => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(
            recoveries,
            if recovered { vec![plugin] } else { vec![] },
            "{outcome}"
        );
        let state_request = instructions.iter().position(|instruction| {
            matches!(instruction, ScreenInstruction::RequestStateUpdateForPlugins)
        });
        // A cancelled attachment takes the success path without publishing an instance.
        assert_eq!(state_request.is_some(), outcome != "failed", "{outcome}");
        if recovered {
            let recovery = instructions
                .iter()
                .position(|instruction| {
                    matches!(instruction, ScreenInstruction::PluginRecovered(_))
                })
                .unwrap();
            assert!(recovery < state_request.unwrap());
        }
        test.bridge.unload_plugin(plugin).unwrap();
    }
}

#[test]
fn attach_whose_plugin_data_cannot_be_prepared_still_attaches() {
    let mut test = TestBridge::new();
    test.connect(&[ClientId::new(1)]);
    for id in [1, 2] {
        let context = test.peer_context(id, 1, "idle");
        test.load(context).unwrap();
    }
    let originals = [1, 2].map(|id| test.instance_id(PluginId::new(id), ClientId::new(1)));
    let _ = test.receiver::<PluginInstruction>().try_iter().count();
    let _hidden = HiddenTemporaryRoot::new(&test);
    test.bridge.add_client(ClientId::new(2)).unwrap();
    assert!(test.bridge.client_is_connected(&ClientId::new(2)));
    // Like a load that fails on the executor for a new client, each failure finishes that
    // client's load. Every plugin is tried for the new client, not only the first.
    let mut finished = vec![];
    for (instruction, _) in test.receiver::<PluginInstruction>().try_iter() {
        if let PluginInstruction::ApplyCachedEvents {
            load_id,
            plugin_ids,
            done_receiving_permissions,
        } = instruction
        {
            finished.extend(plugin_ids.iter().copied());
            let (shutdown, _) = tokio::sync::mpsc::channel(1);
            test.bridge
                .apply_cached_events_for_load(
                    load_id,
                    plugin_ids,
                    done_receiving_permissions,
                    shutdown,
                )
                .unwrap();
        }
    }
    // add_client walks plugins in map order, so only the set of finished loads is fixed.
    finished.sort();
    assert_eq!(finished, vec![PluginId::new(1), PluginId::new(2)]);
    assert!(test.bridge.loading_plugins.is_empty());
    for (id, original) in [1, 2].into_iter().zip(originals) {
        let plugin = PluginId::new(id);
        // The plugin still runs for the client that had it, and is not failed for it.
        assert_eq!(test.instance_id(plugin, ClientId::new(1)), original);
        assert!(!test.bridge.latest_plugin_errors.contains_key(&plugin));
        assert!(!test
            .bridge
            .cached_events_for_pending_plugins
            .contains_key(&plugin));
        assert!(!test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .contains(plugin, ClientId::new(2)));
    }
}

#[test]
fn attach_rejected_by_the_executor_fails_only_the_new_clients_load() {
    let mut test = TestBridge::new();
    let rejected = PluginId::new(1);
    let loaded = PluginId::new(2);
    test.connect(&[ClientId::new(1)]);
    for id in [1, 2] {
        let context = test.peer_context(id, 1, "idle");
        test.load(context).unwrap();
    }
    let original = test.instance_id(rejected, ClientId::new(1));
    let _ = test.receiver::<PluginInstruction>().try_iter().count();
    test.bridge.plugin_executor.unregister_plugin(rejected);
    test.bridge.add_client(ClientId::new(2)).unwrap();
    assert!(test.bridge.client_is_connected(&ClientId::new(2)));
    test.wait_for_executor(loaded);
    let mut finished = vec![];
    for (instruction, _) in test.receiver::<PluginInstruction>().try_iter() {
        match instruction {
            PluginInstruction::PluginFailed { plugin_id, .. } => {
                panic!("plugin {plugin_id} failed session-wide")
            },
            PluginInstruction::ApplyCachedEvents {
                load_id,
                plugin_ids,
                done_receiving_permissions,
            } => {
                finished.extend(plugin_ids.iter().copied());
                let (shutdown, _) = tokio::sync::mpsc::channel(1);
                test.bridge
                    .apply_cached_events_for_load(
                        load_id,
                        plugin_ids,
                        done_receiving_permissions,
                        shutdown,
                    )
                    .unwrap();
            },
            _ => {},
        }
    }
    // add_client walks plugins in map order, so only the set of finished loads is fixed.
    finished.sort();
    assert_eq!(finished, vec![rejected, loaded]);
    assert!(test.bridge.loading_plugins.is_empty());
    // The rejected plugin still runs for the client that had it, and is not failed for it.
    assert_eq!(test.instance_id(rejected, ClientId::new(1)), original);
    let map = test.bridge.plugin_map.lock().unwrap();
    assert!(!map.contains(rejected, ClientId::new(2)));
    // A rejection for one plugin does not stop the others loading for the new client.
    assert!(map.contains(loaded, ClientId::new(2)));
    drop(map);
    for plugin in [rejected, loaded] {
        assert!(!test.bridge.latest_plugin_errors.contains_key(&plugin));
        assert!(!test
            .bridge
            .cached_events_for_pending_plugins
            .contains_key(&plugin));
    }
}

#[test]
fn deferred_reload_whose_data_cannot_be_prepared_does_not_fail_the_replay() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    test.connect(&[ClientId::new(1)]);
    let context = test.peer_context(1, 1, "idle");
    test.load(context).unwrap();
    test.bridge.pending_plugin_id_reloads.insert(plugin);
    let _hidden = HiddenTemporaryRoot::new(&test);
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge
        .apply_cached_events(vec![plugin], false, shutdown)
        .unwrap();
    assert!(test.bridge.pending_plugin_id_reloads.is_empty());
    test.finish_failed_reload(plugin);
    assert_failed_to_prepare(&test, plugin);
}

#[test]
fn failed_reload_preparation_cleans_up_instances_and_workers_before_recovery() {
    for failure in ["unreadable", "declaration", "repository"] {
        let mut test = TestBridge::new();
        let plugin = PluginId::new(1);
        let client = ClientId::new(1);
        test.connect(&[client]);
        let source = r#"
(yinz-declare-pane)
(yinz-register-workers (hash "probe" (lambda (name payload) (yinz-command (hash "SetTimeout" 0)))))
(define (load config)
  (yinz-command (hash "Subscribe" '("BeforeClose")))
  (yinz-post-worker "probe" "ready" ""))
(define (update event)
  (when (equal? event "BeforeClose") (yinz-command (hash "SetSelectable" #f))) #f)
(define (unload) (yinz-command (hash "SetSelectable" #t)))
(define (render rows cols) "ready")
"#;
        let mut context = test.context(1, 1, source);
        let path = context.plugin_config.path.clone();
        if failure == "repository" {
            context.plugin_config.location =
                RunPluginLocation::Git(yinz_types::input::git_plugin::GitPlugin {
                    repo: test._dirs[0].path().display().to_string(),
                    entrypoint: "1.scm".into(),
                    revision: None,
                });
            context.plugin_config.repository_root = Some(test._dirs[0].path().to_owned());
        }
        let scratch = context.plugin_own_data_dir.clone();
        let events = FileEvents::new(scratch.parent().unwrap());
        test.load(context).unwrap();
        let instructions = test.receiver::<PluginInstruction>();
        let worker_generation = loop {
            let (instruction, _) = instructions.recv_timeout(rv::default_timeout()).unwrap();
            if let PluginInstruction::PluginReply(_, _, generation, Event::Timer(_), _) =
                instruction
            {
                break generation;
            }
        };
        let original = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(plugin, Some(client))
            .unwrap();
        let workers = {
            let running = original.lock().unwrap();
            *running.env().permissions.lock().unwrap() =
                Some(HashSet::from([PermissionType::ChangeApplicationState]));
            running.env().workers.clone().unwrap()
        };
        assert!(workers.contains(worker_generation));
        if failure == "declaration" {
            std::fs::write(&path, "(yinz-declare-pane 42)").unwrap();
        } else {
            std::fs::remove_file(&path).unwrap();
        }
        test.bridge.reload_plugin_with_id(plugin).unwrap();
        test.finish_failed_reload(plugin);
        assert!(original.lock().unwrap().is_disposed(), "{failure}");
        assert!(!workers.contains(worker_generation), "{failure}");
        assert!(test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(plugin, None)
            .is_none());
        let cleanup: Vec<_> = test
            .receiver::<ScreenInstruction>()
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ScreenInstruction::SetSelectable(_, value) => Some(value),
                _ => None,
            })
            .collect();
        assert_eq!(
            cleanup,
            [false, true],
            "{failure}: BeforeClose and unload run once"
        );
        drop(original);
        events.wait("failed reload releases runtime and worker data", || {
            !scratch.exists()
        });

        std::fs::write(
            &path,
            "(yinz-declare-pane) (define (render rows cols) \"recovered\")",
        )
        .unwrap();
        let failed_load = test.bridge.load_ids[&plugin];
        test.bridge.reload_plugin_with_id(plugin).unwrap();
        // Repository preparation runs outside the executor, so wait for its completion message.
        loop {
            let (instruction, _) = instructions.recv_timeout(rv::default_timeout()).unwrap();
            if let PluginInstruction::ManifestPrepared(ticket) = instruction {
                test.bridge.manifest_prepared(ticket).unwrap();
                continue;
            }
            if matches!(instruction, PluginInstruction::ApplyCachedEvents { load_id, .. } if load_id != failed_load && test.bridge.load_is_current(plugin, load_id))
            {
                break;
            }
        }
        test.finish_reload(plugin);
        assert!(
            !test.bridge.latest_plugin_errors.contains_key(&plugin),
            "{failure}"
        );
        assert!(!test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(plugin, None)
            .unwrap()
            .lock()
            .unwrap()
            .is_disposed());
        test.bridge.unload_plugin(plugin).unwrap();
    }
}

#[test]
fn departing_client_releases_its_data_while_another_client_stays() {
    let mut test = TestBridge::new();
    test.connect(&[ClientId::new(1), ClientId::new(2)]);
    let one = test.peer_context(1, 1, "idle");
    let one_path = one.plugin_own_data_dir.clone();
    let events = FileEvents::new(one_path.parent().unwrap());
    test.load(one).unwrap();
    let two = test.peer_context(1, 2, "idle");
    let two_path = two.plugin_own_data_dir.clone();
    test.load(two).unwrap();
    test.bridge.remove_client(ClientId::new(1));
    events.wait("departing client scratch cleanup", || !one_path.exists());
    assert!(two_path.exists());
    test.bridge
        .cleanup(Instant::now() + rv::remaining(Duration::from_secs(1)));
    events.wait("remaining client scratch cleanup", || !two_path.exists());
}

#[test]
fn outstanding_work_keeps_data_alive_after_host_drop() {
    let witness;
    {
        let mut test = TestBridge::new();
        witness = test.witness();
        let root = test.bridge.temporary_root.path().to_path_buf();
        let events = FileEvents::new(root.parent().unwrap());
        let context = test.peer_context(1, 1, "idle");
        let path = context.plugin_own_data_dir.clone();
        let in_flight = context.clone();
        test.load(context).unwrap();
        let started = yinz_test_support::Watched::new(false);
        let release = yinz_test_support::Watched::new(false);
        let observed = started.clone();
        let finish = release.clone();
        struct Release(yinz_test_support::Watched<bool>);
        impl Drop for Release {
            fn drop(&mut self) {
                *self.0.lock() = true
            }
        }
        let _guard = Release(release.clone());
        test.bridge.plugin_executor.execute_for_plugin_tagged(
            PluginId::new(1),
            "outstanding work",
            false,
            move |_, _, _| {
                let _in_flight = in_flight;
                *observed.lock() = true;
                finish.wait_until(
                    "release of outstanding work",
                    Duration::from_secs(30),
                    |done| done.then_some(()),
                );
            },
        );
        started.wait_until(
            "work to start",
            rv::remaining(Duration::from_secs(30)),
            |started| started.then_some(()),
        );
        let deadline = Instant::now();
        test.bridge.cleanup(deadline);
        test.bridge.wait_for_cleanup(deadline);
        assert!(path.exists());
        assert!(root.exists());
        *release.lock() = true;
        events.wait("last work owner and host root cleanup", || !root.exists());
    }
    let r = witness.snapshot();
    r.clean();
    r.id("disposer");
    assert!(r.has("map dropped"));
}

#[test]
fn steel_workers_release_their_shared_temporary_data_after_unload() {
    let mut test = TestBridge::new();
    let context = test.context(
        1,
        1,
        r#"
(yinz-register-workers (hash "probe" (lambda (name payload) (yinz-command (hash "SetTimeout" 0)))))
(define (load config) (yinz-post-worker "probe" "ready" ""))
"#,
    );
    let path = context.plugin_own_data_dir.clone();
    let events = FileEvents::new(path.parent().unwrap());
    test.load(context).unwrap();
    let instructions = test.receiver::<PluginInstruction>();
    loop {
        let (instruction, _) = instructions.recv_timeout(rv::default_timeout()).unwrap();
        if matches!(
            instruction,
            PluginInstruction::PluginReply(_, _, _, Event::Timer(_), _)
        ) {
            break;
        }
    }
    test.bridge.unload_plugin(PluginId::new(1)).unwrap();
    events.wait("Scheme instance and worker cleanup", || !path.exists());
}

fn fail_load(manifest: &std::path::Path, pane: bool) {
    let command = if pane {
        r#"command "./peer" "ready" "replacement failed"
pane"#
    } else {
        r#"command "./peer" "marker" "fail:replacement failed""#
    };
    std::fs::write(manifest, format!("runner \"exec\"\n{command}\n")).unwrap();
}

fn assert_unload_cancels_queued_reload(failed: bool) {
    let mut test = TestBridge::new();
    test.connect(&[ClientId::new(1)]);
    let context = test.peer_context(1, 1, "idle");
    let path = context.plugin_own_data_dir.clone();
    let events = FileEvents::new(path.parent().unwrap());
    let source = context.plugin_config.path.join("plugin.kdl");
    test.load(context).unwrap();
    if failed {
        let original = std::fs::read(&source).unwrap();
        fail_load(&source, false);
        test.bridge.reload_plugin_with_id(PluginId::new(1)).unwrap();
        test.finish_failed_reload(PluginId::new(1));
        assert!(!path.exists());
        std::fs::write(&source, original).unwrap();
    }
    let started = yinz_test_support::Watched::new(false);
    let release = yinz_test_support::Watched::new(false);
    let observed = started.clone();
    let finish = release.clone();
    test.bridge.plugin_executor.execute_for_plugin_tagged(
        PluginId::new(1),
        "hold executor",
        false,
        move |_, _, _| {
            *observed.lock() = true;
            finish.wait_until("release executor", Duration::from_secs(30), |done| {
                done.then_some(())
            });
        },
    );
    started.wait_until(
        "executor to start",
        rv::remaining(Duration::from_secs(30)),
        |started| started.then_some(()),
    );
    test.bridge.reload_plugin_with_id(PluginId::new(1)).unwrap();
    test.bridge.add_client(ClientId::new(2)).unwrap();
    test.bridge.unload_plugin(PluginId::new(1)).unwrap();
    assert!(test
        .bridge
        .run_plugin_of_plugin_id(PluginId::new(1))
        .is_none());
    let done = yinz_test_support::Watched::new(false);
    let observed = done.clone();
    // Queue before releasing the executor, while the live unload has not unregistered it.
    test.bridge.plugin_executor.execute_for_plugin_tagged(
        PluginId::new(1),
        "observe unloaded reload",
        false,
        move |_, _, _| *observed.lock() = true,
    );
    *release.lock() = true;
    done.wait_until(
        "queued reload completion",
        rv::remaining(Duration::from_secs(30)),
        |done| done.then_some(()),
    );
    events.wait("unloaded instance cleanup", || !path.exists());
    assert!(test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .plugin_ids()
        .is_empty());
    assert_eq!(
        std::fs::read_dir(test.bridge.temporary_root.path())
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn unload_cancels_a_queued_reload_and_client_load() {
    assert_unload_cancels_queued_reload(false);
}

#[test]
fn unload_cancels_a_queued_recovery_after_load_failure() {
    assert_unload_cancels_queued_reload(true);
}

#[test]
fn reconnecting_before_client_cleanup_replaces_only_the_cancelled_instance() {
    let mut test = TestBridge::new();
    test.connect(&[ClientId::new(1), ClientId::new(2)]);
    let one = test.peer_context(1, 1, "declared");
    let path = one.plugin_own_data_dir.clone();
    test.load(one).unwrap();
    let two = test.peer_context(1, 2, "declared");
    let other_path = two.plugin_own_data_dir.clone();
    test.load(two).unwrap();
    let generation = |client| {
        test.bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(PluginId::new(1), Some(ClientId::new(client)))
            .unwrap()
            .lock()
            .unwrap()
            .generation()
            .unwrap()
    };
    let original_generation = generation(1);
    let other_generation = generation(2);
    let started = yinz_test_support::Watched::new(false);
    let release = yinz_test_support::Watched::new(false);
    let observed = started.clone();
    let finish = release.clone();
    test.bridge.plugin_executor.execute_for_plugin_tagged(
        PluginId::new(1),
        "hold executor",
        false,
        move |_, _, _| {
            *observed.lock() = true;
            finish.wait_until("release executor", Duration::from_secs(30), |done| {
                done.then_some(())
            });
        },
    );
    started.wait_until(
        "executor to start",
        rv::remaining(Duration::from_secs(30)),
        |started| started.then_some(()),
    );
    test.bridge.remove_client(ClientId::new(1));
    test.bridge.add_client(ClientId::new(1)).unwrap();
    let done = yinz_test_support::Watched::new(false);
    let observed = done.clone();
    test.bridge.plugin_executor.execute_for_plugin_tagged(
        PluginId::new(1),
        "observe cleanup",
        false,
        move |_, _, _| *observed.lock() = true,
    );
    *release.lock() = true;
    done.wait_until(
        "client cleanup",
        rv::remaining(Duration::from_secs(30)),
        |done| done.then_some(()),
    );
    assert!(
        !path.exists(),
        "the cancelled instance released its scratch directory"
    );
    assert!(
        other_path.exists(),
        "the other client's scratch directory survived"
    );
    let map = test.bridge.plugin_map.lock().unwrap();
    assert!(map.contains(PluginId::new(1), ClientId::new(1)));
    let replacement = map
        .get_running_plugin(PluginId::new(1), Some(ClientId::new(1)))
        .unwrap();
    let replacement = replacement.lock().unwrap();
    assert_ne!(replacement.generation().unwrap(), original_generation);
    assert_ne!(replacement.env().plugin_own_data_dir, path);
    assert!(replacement.env().plugin_own_data_dir.exists());
    let other = map
        .get_running_plugin(PluginId::new(1), Some(ClientId::new(2)))
        .unwrap();
    assert_eq!(
        other.lock().unwrap().generation().unwrap(),
        other_generation
    );
}

#[test]
fn manifest_bridge_reject_repeated_id_url_and_alias_pipes_until_explicit_reload() {
    {
        for failed_load in [false, true] {
            let mut test = TestBridge::new();
            let plugin = PluginId::new(1);
            let client = ClientId::new(1);
            test.bridge.add_client(client).unwrap();
            let context = test.peer_context(1, 1, if failed_load { "load-error" } else { "crash" });
            let path = context.plugin_config.path.join("plugin.kdl");
            let good =
                "runner \"exec\"\ncommand \"./peer\" \"recipient\"\npermissions \"ReadCliPipes\"\n";
            let loaded = test.load(context);
            if failed_load {
                assert!(loaded.is_err());
            } else {
                loaded.unwrap();
            }
            let run = test.bridge.run_plugin_of_plugin_id(plugin).unwrap();
            let aliases =
                PluginAliases::from_data(BTreeMap::from([("recipient".into(), run.clone())]));
            test.pipe(plugin, "first");
            test.settle(plugin);
            assert_eq!(test.pipe_failures(), ["first"]);
            std::fs::write(&path, good).unwrap();
            test.bridge.cache_plugin_events(plugin);
            let next_plugin = test.bridge.next_plugin_id;
            for target in [
                format!("plugin_{plugin}"),
                format!("file:{}", path.display()),
                "recipient".into(),
            ] {
                for _ in 0..2 {
                    let recipients = if target.starts_with("plugin_") {
                        vec![(plugin, None)]
                    } else {
                        let run = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
                            &target,
                            &None,
                            Some(&aliases),
                            None,
                        )
                        .unwrap();
                        test.bridge
                            .get_or_load_plugins(
                                run,
                                Size::default(),
                                None,
                                false,
                                false,
                                None,
                                None,
                                None,
                                Some(client),
                                None,
                                false,
                                true,
                            )
                            .unwrap()
                    };
                    assert_eq!(recipients.len(), 1, "{target}");
                    let (shutdown, _) = tokio::sync::mpsc::channel(1);
                    test.bridge
                        .pipe_messages(
                            recipients
                                .into_iter()
                                .map(|(id, owner)| {
                                    (
                                        Some(id),
                                        owner,
                                        PipeMessage::new(
                                            PipeSource::Cli("retry".into()),
                                            "retry",
                                            &None,
                                            &None,
                                            true,
                                        ),
                                    )
                                })
                                .collect(),
                            shutdown,
                            None,
                        )
                        .unwrap();
                    test.settle(plugin);
                    assert!(
                        test.receiver::<PluginInstruction>().try_iter().all(
                            |(instruction, _)| !matches!(
                                instruction,
                                PluginInstruction::PipeCompleted(_)
                            )
                        ),
                        "unavailable recipients must not be invoked: {target}"
                    );
                    assert_eq!(test.pipe_failures(), ["retry"]);
                    assert_eq!(
                        test.bridge.next_plugin_id, next_plugin,
                        "a failed destination must not lazily reload"
                    );
                }
            }
            test.bridge.reload_plugin_with_id(plugin).unwrap();
            test.finish_reload(plugin);
            test.pipe(plugin, "recovered");
            test.settle(plugin);
            assert_eq!(test.pipe_acknowledgements(), ["recovered"]);
            test.bridge.unload_plugin(plugin).unwrap();
        }
    }
}

#[test]
fn runtime_failure_while_waiting_for_permissions_rejects_cached_and_new_pipes() {
    for source in [RECOVERABLE_SCHEME, "(void)"] {
        for fail_before_load_report in [false, true] {
            let mut test = TestBridge::new();
            let plugin = PluginId::new(1);
            let context = test.context(1, 1, source);
            test.load(context).unwrap();
            let instance = test.instance_id(plugin, ClientId::new(1));
            let run = test.bridge.run_plugin_of_plugin_id(plugin).unwrap();
            test.bridge.loading_plugins.insert((plugin, run));
            test.bridge.cache_plugin_events(plugin);
            test.pipe(plugin, "cached");
            let (shutdown, _) = tokio::sync::mpsc::channel(1);
            if !fail_before_load_report {
                test.bridge
                    .apply_cached_events(vec![plugin], false, shutdown.clone())
                    .unwrap();
            }
            test.bridge
                .plugin_failed(
                    plugin,
                    None,
                    None,
                    Some(instance),
                    "runtime failed while awaiting permissions".into(),
                    false,
                )
                .unwrap();
            if fail_before_load_report {
                test.bridge
                    .apply_cached_events(vec![plugin], false, shutdown)
                    .unwrap();
            }
            test.settle(plugin);
            assert_eq!(test.pipe_failures(), ["cached"]);
            test.pipe(plugin, "retry");
            assert_eq!(test.pipe_failures(), ["retry"]);
            test.bridge.unload_plugin(plugin).unwrap();
            assert!(test.pipe_outcomes().is_empty());
        }
    }
}

#[test]
fn executor_rejection_fails_delivery_and_retirement_once() {
    for (cached, reload) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut test = TestBridge::new();
        let plugin = PluginId::new(1);
        let context = test.peer_context(1, 1, "declared");
        test.load(context).unwrap();
        if cached {
            test.bridge.cache_plugin_events(plugin);
        }
        test.bridge.plugin_executor.unregister_plugin(plugin);
        test.pipe(plugin, "rejected");
        if cached {
            assert!(test.pipe_outcomes().is_empty());
            let (shutdown, _) = tokio::sync::mpsc::channel(1);
            test.bridge
                .apply_cached_events(vec![plugin], true, shutdown)
                .unwrap();
        }
        let outcomes = test.pipe_outcomes();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].0, "rejected");
        assert!(outcomes[0]
            .1
            .as_ref()
            .unwrap_err()
            .contains("executor rejected"));
        assert!(test.bridge.pending_pipes.take_ready().is_empty());
        let instance = test.instance_id(plugin, ClientId::new(1));
        let request = test.bridge.pending_pipes.begin("retirement");
        test.bridge
            .pending_pipes
            .processing(request, plugin, instance);
        assert!(test
            .complete(vec![pipe_completion(
                plugin,
                instance,
                request,
                PipeStateChange::Block
            )])
            .is_empty());
        if reload {
            test.bridge.reload_plugin_with_id(plugin).unwrap();
        } else {
            test.bridge.unload_plugin(plugin).unwrap();
        }
        assert_eq!(test.pipe_failures(), ["retirement"]);
        test.bridge.unload_plugin(plugin).unwrap();
        assert!(test.pipe_outcomes().is_empty());
    }
}

#[test]
fn callback_and_render_output_precede_success_without_processing_screen_messages() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let context = test.peer_context(1, 1, "ordered");
    test.load(context).unwrap();
    let instance = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(plugin, None)
        .unwrap();
    instance
        .lock()
        .unwrap()
        .env_mut()
        .set_permissions(HashSet::from([PermissionType::ReadCliPipes]));
    test.pipe(plugin, "ordered");
    test.settle(plugin);
    for (instruction, _) in test.receiver::<PluginInstruction>().try_iter() {
        if let PluginInstruction::PipeCompleted(completion) = instruction {
            let outcomes = test.bridge.update_cli_pipe_state(vec![completion]);
            test.bridge.send_pipe_outcomes(outcomes);
        }
    }
    let observed: Vec<_> = test
        .receiver::<ServerInstruction>()
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ServerInstruction::CliPipeOutput(pipe, output) => {
                assert_eq!(pipe, "ordered");
                Some(output)
            },
            ServerInstruction::UnblockCliPipeInput(pipe) => {
                assert_eq!(pipe, "ordered");
                Some("success".into())
            },
            ServerInstruction::CliPipeError(_, error) => panic!("{error}"),
            _ => None,
        })
        .collect();
    assert_eq!(observed, ["callback", "render", "success"]);
    assert!(test
        .receiver::<ScreenInstruction>()
        .try_iter()
        .any(|(instruction, _)| matches!(instruction, ScreenInstruction::PluginBytes(_))));
    test.bridge.unload_plugin(plugin).unwrap();
}

#[test]
fn failed_replacement_retires_old_instance_holds() {
    for source in ["declared", "idle"] {
        let mut test = TestBridge::new();
        let plugin = PluginId::new(1);
        let client = ClientId::new(1);
        let context = test.peer_context(1, 1, source);
        let path = context.plugin_config.path.clone();
        test.load(context).unwrap();
        let instance = test.instance_id(plugin, client);
        let request = test.bridge.pending_pipes.begin("held");
        test.bridge
            .pending_pipes
            .processing(request, plugin, instance);
        assert!(test
            .complete(vec![pipe_completion(
                plugin,
                instance,
                request,
                PipeStateChange::Block
            )])
            .is_empty());
        fail_load(&path.join("plugin.kdl"), source == "declared");
        test.bridge.reload_plugin_with_id(plugin).unwrap();
        test.settle(plugin);
        assert_eq!(test.pipe_failures(), ["held"]);
        assert!(test.pipe_outcomes().is_empty());
        test.bridge.unload_plugin(plugin).unwrap();
    }
}

#[test]
fn runtime_failure_keeps_the_healthy_peer_and_stale_failures_cannot_retire_a_reload() {
    {
        let mut test = TestBridge::new();
        let plugin = PluginId::new(1);
        let first = ClientId::new(1);
        let peer = ClientId::new(2);
        test.bridge.add_client(first).unwrap();
        test.bridge.add_client(peer).unwrap();
        let context = test.peer_context(1, 1, "crash");
        test.load(context).unwrap();
        let old = test.instance_id(plugin, first);
        let context = test.peer_context(1, 2, "recipient");
        test.load(context).unwrap();
        let healthy = test.instance_id(plugin, peer);
        test.pipe(plugin, "fanout");
        test.settle(plugin);
        assert_eq!(test.pipe_failures(), ["fanout"]);
        test.bridge
            .plugin_failed(
                plugin,
                None,
                None,
                Some(old),
                "failed instance".into(),
                false,
            )
            .unwrap();
        test.settle(plugin);
        test.pipe(plugin, "healthy-peer");
        test.settle(plugin);
        assert_eq!(test.pipe_acknowledgements(), ["healthy-peer"]);
        assert_eq!(test.instance_id(plugin, peer), healthy);
        test.bridge.reload_plugin_with_id(plugin).unwrap();
        test.finish_reload(plugin);
        test.bridge
            .plugin_failed(plugin, None, None, Some(old), "stale failure".into(), false)
            .unwrap();
        test.pipe(plugin, "replacement");
        test.settle(plugin);
        assert_eq!(test.pipe_acknowledgements(), ["replacement"]);
        test.bridge.unload_plugin(plugin).unwrap();
    }
}

/// What each `PluginBytes` the bridge sent for `plugin` drew, in order.
fn frames(test: &mut TestBridge, plugin: PluginId) -> Vec<String> {
    frames_by_client(test, plugin)
        .into_iter()
        .map(|(_, drawn)| drawn)
        .collect()
}

/// [`frames`], with the client each one was drawn for.
fn frames_by_client(test: &mut TestBridge, plugin: PluginId) -> Vec<(ClientId, String)> {
    test.receiver::<ScreenInstruction>()
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ScreenInstruction::PluginBytes(assets) => Some(assets),
            _ => None,
        })
        .flatten()
        .filter(|asset| asset.plugin_id == plugin)
        .filter_map(|asset| {
            let drawn = String::from_utf8_lossy(&asset.bytes).into_owned();
            let start = drawn.find("size ")?;
            let end = start + drawn[start..].find(';')?;
            Some((asset.client_id, drawn[start..end].to_owned()))
        })
        .collect()
}

fn a_plugin_that_draws_its_size(test: &mut TestBridge) -> PluginId {
    let plugin = PluginId::new(1);
    let context = test.peer_context(1, 1, "size");
    test.load(context).unwrap();
    test.settle(plugin);
    let _ = frames(test, plugin);
    plugin
}

/// Resizes queued behind a busy plugin are drawn once, at the newest size, rather than replayed
/// one by one after the plugin frees up - which is what a pane-edge drag over a slow plugin
/// used to cost: seconds of stale frames ahead of the next key.
///
/// Counting frames is deliberate here and cannot vary: the executor is held while all four
/// resizes are queued, so every one of them is issued before any of them runs.
#[test]
fn resizes_queued_behind_a_busy_plugin_draw_only_the_newest_size() {
    let mut test = TestBridge::new();
    let plugin = a_plugin_that_draws_its_size(&mut test);
    let (shutdown, _shutdown_receiver) = tokio::sync::mpsc::channel(1);

    let release = test.hold_executor(plugin);
    for columns in [30, 31, 32, 33] {
        test.bridge
            .resize_plugin(plugin, columns, 10, shutdown.clone())
            .unwrap();
    }
    release.send(()).unwrap();
    test.settle(plugin);
    assert_eq!(frames(&mut test, plugin), ["size 10x33"]);

    // A drag that ends where it began still draws: the screen resized the pane to the size in
    // between, whose render was skipped.
    let release = test.hold_executor(plugin);
    for columns in [40, 33] {
        test.bridge
            .resize_plugin(plugin, columns, 10, shutdown.clone())
            .unwrap();
    }
    release.send(()).unwrap();
    test.settle(plugin);
    assert_eq!(frames(&mut test, plugin), ["size 10x33"]);

    // And a resize to the size it already has, with nothing skipped, still draws nothing.
    test.bridge
        .resize_plugin(plugin, 33, 10, shutdown.clone())
        .unwrap();
    test.settle(plugin);
    assert!(frames(&mut test, plugin).is_empty());
    test.bridge.unload_plugin(plugin).unwrap();
}

/// A shared instance rekeyed to another client when its owner leaves keeps its record of the
/// last resize it ran, so a drag that ends where it began still draws. Keyed by client, the
/// record stayed behind with the departed owner, and the rekeyed instance took the final resize
/// as its first: same size, nothing skipped, no frame.
///
/// The one frame counted cannot vary: the setup's frames are drained first, and the executor is
/// held while both resizes are queued, so both are issued before either runs.
#[test]
fn a_rekeyed_shared_plugin_still_draws_a_drag_that_ends_where_it_began() {
    let mut test = TestBridge::new();
    let owner = ClientId::new(1);
    let new_owner = ClientId::new(2);
    let plugin = a_shared_plugin_that_draws_its_size(&mut test, owner, &[owner, new_owner]);
    let (shutdown, _shutdown_receiver) = tokio::sync::mpsc::channel(1);
    test.bridge
        .resize_plugin(plugin, 30, 10, shutdown.clone())
        .unwrap();
    test.settle(plugin);
    test.bridge.remove_client(owner);
    test.settle(plugin);
    assert_eq!(
        test.bridge
            .plugin_map
            .lock()
            .unwrap()
            .owner_client_ids_of_plugin_id(plugin),
        [new_owner]
    );
    let _ = frames(&mut test, plugin);

    let release = test.hold_executor(plugin);
    for columns in [40, 30] {
        test.bridge
            .resize_plugin(plugin, columns, 10, shutdown.clone())
            .unwrap();
    }
    release.send(()).unwrap();
    test.settle(plugin);
    assert_eq!(frames(&mut test, plugin), ["size 10x30"]);
    test.bridge.unload_plugin(plugin).unwrap();
}

/// A shared plugin that draws its size, owned by `owner`, with every one of `clients` attached.
fn a_shared_plugin_that_draws_its_size(
    test: &mut TestBridge,
    owner: ClientId,
    clients: &[ClientId],
) -> PluginId {
    for client in clients {
        test.bridge.add_client(*client).unwrap();
    }
    let path = yinz_test_support::stage_sdk_peer(test._dirs[0].path(), "size", "pane");
    let mut run =
        yinz_runtime::plugin_location::run_plugin_from_url(&format!("file:{}", path.display()))
            .unwrap();
    run.configuration.insert("shared", "true");
    let (plugin, _) = test
        .bridge
        .load_plugin(
            &Some(run),
            None,
            Size { rows: 10, cols: 80 },
            None,
            false,
            Some(owner),
            shown(),
        )
        .unwrap();
    test.settle(plugin);
    let (shutdown, _shutdown_receiver) = tokio::sync::mpsc::channel(1);
    test.bridge
        .apply_cached_events(vec![plugin], false, shutdown)
        .unwrap();
    test.settle(plugin);
    plugin
}

/// A coalesced resize draws for the clients connected when it draws, not for those connected
/// when it was queued. The job that draws is the oldest one queued, so a client that attached
/// during the drag would otherwise get no frame at the final size, and one that left would
/// still be drawn for.
///
/// One frame per client cannot vary: the executor is held across both resizes and the change of
/// clients, so a single job draws, once for each client connected when it runs.
#[test]
fn a_coalesced_resize_draws_for_the_clients_connected_when_it_draws() {
    let mut test = TestBridge::new();
    let owner = ClientId::new(1);
    let leaving = ClientId::new(2);
    let joining = ClientId::new(3);
    let plugin = a_shared_plugin_that_draws_its_size(&mut test, owner, &[owner, leaving]);
    let (shutdown, _shutdown_receiver) = tokio::sync::mpsc::channel(1);
    let _ = frames(&mut test, plugin);

    let release = test.hold_executor(plugin);
    for columns in [30, 31] {
        test.bridge
            .resize_plugin(plugin, columns, 10, shutdown.clone())
            .unwrap();
    }
    test.bridge.remove_client(leaving);
    test.bridge.add_client(joining).unwrap();
    release.send(()).unwrap();
    test.settle(plugin);

    let mut drawn = frames_by_client(&mut test, plugin);
    drawn.sort_by_key(|(client, _)| *client);
    assert_eq!(
        drawn,
        [
            (owner, "size 10x31".to_owned()),
            (joining, "size 10x31".to_owned())
        ]
    );
    test.bridge.unload_plugin(plugin).unwrap();
}

/// A resize that queues nothing - here because the plugin is pending again, so the size is
/// cached for when it is ready - must not supersede one that is already queued: nothing would
/// draw in its place.
///
/// The one frame counted cannot vary: the executor is held while the first resize queues its
/// job, and the second queues none, so exactly one job runs once it is released.
#[test]
fn a_resize_that_queues_nothing_does_not_cancel_a_queued_one() {
    let mut test = TestBridge::new();
    let plugin = a_plugin_that_draws_its_size(&mut test);
    let (shutdown, _shutdown_receiver) = tokio::sync::mpsc::channel(1);

    let release = test.hold_executor(plugin);
    test.bridge
        .resize_plugin(plugin, 40, 10, shutdown.clone())
        .unwrap();
    test.bridge
        .cached_resizes_for_pending_plugins
        .insert(plugin, (10, 40));
    test.bridge
        .resize_plugin(plugin, 50, 10, shutdown.clone())
        .unwrap();
    release.send(()).unwrap();
    test.settle(plugin);
    assert_eq!(frames(&mut test, plugin), ["size 10x40"]);
    assert_eq!(
        test.bridge.cached_resizes_for_pending_plugins[&plugin],
        (10, 50)
    );
    test.bridge
        .cached_resizes_for_pending_plugins
        .remove(&plugin);
    test.bridge.unload_plugin(plugin).unwrap();
}

#[test]
fn a_resize_after_unload_leaves_no_resize_slot_behind() {
    let mut test = TestBridge::new();
    let plugin = a_plugin_that_draws_its_size(&mut test);
    let (shutdown, _shutdown_receiver) = tokio::sync::mpsc::channel(1);
    test.bridge
        .resize_plugin(plugin, 40, 10, shutdown.clone())
        .unwrap();
    assert!(test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .has_resize_slots(plugin));
    test.bridge.unload_plugin(plugin).unwrap();
    test.bridge.resize_plugin(plugin, 50, 10, shutdown).unwrap();
    assert!(!test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .has_resize_slots(plugin));
}

/// A frame is owed by any change of asked size, even back to the one last drawn, and by
/// nothing else; drawing pays it off, and a request after that owes the next one. An instance's
/// first resize draws whatever drew before it. A request queues a job only when one is due and
/// none is queued to draw it.
#[test]
fn a_resize_slot_owes_a_frame_for_each_change_of_size() {
    let slot = crate::plugin_map::ResizeSlot::new(10, 80);
    assert_eq!(slot.take_for_render(), (10, 80));
    assert!(
        slot.request(10, 80),
        "an instance's first resize queues a job even at the size it has"
    );
    assert!(slot.begin_job(), "and that job draws");
    slot.note_resize();
    assert_eq!(slot.take_for_render(), (10, 80));
    assert!(!slot.request(10, 80), "the same size owes nothing");
    assert!(!slot.resize_due());

    assert!(slot.request(10, 40));
    assert!(!slot.request(10, 80), "one job is queued already");
    assert!(slot.begin_job(), "a drag that ends where it began");
    assert_eq!(slot.take_for_render(), (10, 80));
    assert!(!slot.resize_due());

    assert!(slot.request(12, 80));
    assert_eq!(slot.wanted(), (12, 80));
    assert!(slot.resize_due(), "reading the size is not drawing it");
    // A render that is not a resize job pays the frame off, and the queued job is still
    // counted until it begins - when it finds nothing to draw.
    assert_eq!(slot.take_for_render(), (12, 80));
    assert!(!slot.request(14, 80), "the queued job will draw this");
    assert!(slot.begin_job());
    assert_eq!(slot.take_for_render(), (14, 80));
    assert!(
        slot.request(16, 80),
        "nothing is queued once the job has begun"
    );
}

/// A job the executor refused never begins, so cancelling it lets the next request queue one;
/// the frame it was to draw is still owed.
#[test]
fn a_resize_slot_queues_again_after_a_refused_job() {
    let slot = crate::plugin_map::ResizeSlot::new(10, 80);
    assert!(slot.request(10, 40));
    slot.cancel_job();
    assert!(
        slot.request(10, 40),
        "the same size is still owed, and nothing is queued to draw it"
    );
    assert!(!slot.request(12, 80), "a job is counted as queued again");
}

/// A resize the executor refuses - the instance has no thread, or its thread died - must not
/// leave the instance waiting on a job that will never run: the next resize still draws.
#[test]
fn a_refused_resize_job_does_not_block_later_resizes() {
    let mut test = TestBridge::new();
    let plugin = a_plugin_that_draws_its_size(&mut test);
    let (shutdown, _shutdown_receiver) = tokio::sync::mpsc::channel(1);

    test.bridge.plugin_executor.unregister_plugin(plugin);
    test.bridge
        .resize_plugin(plugin, 40, 10, shutdown.clone())
        .unwrap();
    test.bridge.plugin_executor.register_plugin(plugin);
    test.bridge
        .resize_plugin(plugin, 50, 10, shutdown.clone())
        .unwrap();
    test.settle(plugin);
    let frames = frames(&mut test, plugin);
    assert!(
        frames.iter().any(|frame| frame == "size 10x50"),
        "{frames:?}"
    );
    test.bridge.unload_plugin(plugin).unwrap();
}

/// A render that runs between queued resizes - a pipe, timer or key the plugin redraws for -
/// draws at the newest size asked for, not at the last one a resize job got to apply. It used
/// to draw several drag steps behind the screen: 30 columns into a pane about 55 wide.
#[test]
fn a_render_between_queued_resizes_draws_at_the_newest_size() {
    let mut test = TestBridge::new();
    let plugin = a_plugin_that_draws_its_size(&mut test);
    let (shutdown, _shutdown_receiver) = tokio::sync::mpsc::channel(1);

    let release = test.hold_executor(plugin);
    test.bridge
        .resize_plugin(plugin, 40, 10, shutdown.clone())
        .unwrap();
    test.pipe(plugin, "redraw");
    test.bridge
        .resize_plugin(plugin, 50, 10, shutdown.clone())
        .unwrap();
    release.send(()).unwrap();
    test.settle(plugin);
    let frames = frames(&mut test, plugin);
    assert!(!frames.is_empty());
    assert!(
        frames.iter().all(|frame| frame == "size 10x50"),
        "{frames:?}"
    );
    test.bridge.unload_plugin(plugin).unwrap();
}

/// An instance whose guest panicked while holding its lock is skipped by a resize, rather than
/// panicking every resize job queued for it after.
///
/// No frame at all is asserted, which no scheduling can change: a skipped instance never draws.
#[test]
fn a_resize_skips_an_instance_whose_lock_is_poisoned() {
    let mut test = TestBridge::new();
    let plugin = a_plugin_that_draws_its_size(&mut test);
    let (shutdown, _shutdown_receiver) = tokio::sync::mpsc::channel(1);
    let instance = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(plugin, None)
        .unwrap();
    let poisoner = instance.clone();
    let _ = std::thread::spawn(move || {
        let _guard = poisoner.lock();
        panic!("a guest panicking while it holds its instance");
    })
    .join();
    assert!(instance.is_poisoned());
    drop(instance);

    for columns in [40, 50] {
        test.bridge
            .resize_plugin(plugin, columns, 10, shutdown.clone())
            .unwrap();
    }
    test.settle(plugin);
    assert!(frames(&mut test, plugin).is_empty());
    test.bridge.unload_plugin(plugin).unwrap();
}

#[test]
fn poisoned_plugin_teardown_releases_resources_without_calling_guest_cleanup() {
    for poison_subscriptions in [false, true] {
        let mut test = TestBridge::new();
        let context = test.peer_context(1, 1, "poison");
        let cache = context.plugin_own_cache_dir.clone();
        std::fs::write(context.plugin_own_data_dir.join("value"), "must not run").unwrap();
        test.load(context).unwrap();
        let plugin = PluginId::new(1);
        let (instance, subscriptions) = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin_and_subscriptions(plugin, ClientId::new(1))
            .unwrap();
        let instance_id = instance.lock().unwrap().instance_id;
        let poisoner = instance.clone();
        assert!(std::thread::spawn(move || {
            if poison_subscriptions {
                let _guard = subscriptions.lock().unwrap();
                panic!("injected subscription panic");
            } else {
                let _guard = poisoner.lock().unwrap();
                panic!("injected instance panic");
            }
        })
        .join()
        .is_err());

        test.bridge.unload_plugin(plugin).unwrap();
        let deadline = Instant::now() + rv::default_timeout();
        loop {
            let (instruction, _) = test
                .receiver::<PluginInstruction>()
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if let PluginInstruction::ReleasePluginInstancePipes(id, released) = instruction {
                assert_eq!((id, released), (plugin, instance_id));
                break;
            }
        }
        let instance = instance.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(instance.is_disposed());
        assert!(instance.failed);
        assert!(!cache.join("saved").exists());
        assert!(!cache.join("unloaded").exists());
    }
}

#[test]
fn queued_steel_reply_survives_map_removal_and_cannot_reach_replacement() {
    for cached in [false, true] {
        let mut test = TestBridge::new();
        let w = test.witness();
        w.watch(&[Cmd::SetSelectable]);
        let id = PluginId::new(1);
        let client = ClientId::new(1);
        let context = test.context(
            1,
            1,
            r#"
(yinz-declare-pane)
(define pending #f)
(define (load config) (set! pending (yinz-sleep 0)))
(define (unload) (yinz-then pending (lambda (ignored) (yinz-command (hash "SetSelectable" #f)))))
"#,
        );
        test.load(context).unwrap();
        let original = test.instance_id(id, client);
        {
            let map = test.bridge.plugin_map.lock().unwrap();
            let plugin = map.get_running_plugin(id, Some(client)).unwrap();
            *plugin.lock().unwrap().env().permissions.lock().unwrap() =
                Some(HashSet::from([PermissionType::ChangeApplicationState]));
        }
        let instructions = test.receiver::<PluginInstruction>();
        let (generation, event, reply) = loop {
            if let PluginInstruction::PluginReply(
                _,
                _,
                generation,
                event @ Event::Timer(_),
                reply,
            ) = instructions.recv_timeout(rv::default_timeout()).unwrap().0
            {
                break (generation, event, reply);
            }
        };
        let release = test.hold_executor(id);
        let (shutdown, _) = tokio::sync::mpsc::channel(1);
        if cached {
            test.bridge
                .cached_events_for_pending_plugins
                .insert(id, vec![]);
        }
        test.bridge
            .plugin_replies(
                id,
                generation,
                vec![(client, event.clone(), Some(reply))],
                shutdown.clone(),
            )
            .unwrap();
        if cached {
            test.bridge
                .apply_cached_events(vec![id], false, shutdown.clone())
                .unwrap();
        }
        // Both normal and cached notifications are queued behind the channel gate.
        test.bridge.unload_plugin(id).unwrap();
        assert!(!test.bridge.plugin_map.lock().unwrap().contains(id, client));
        let (done, finished) = std::sync::mpsc::channel();
        test.bridge
            .plugin_executor
            .execute_for_plugin(id, move |_, _, _| {
                done.send(()).unwrap();
            });
        release.send(()).unwrap();
        finished.recv_timeout(rv::default_timeout()).unwrap();
        assert!(test
            .receiver::<ScreenInstruction>()
            .try_iter()
            .any(|(instruction, _)| matches!(
                instruction,
                ScreenInstruction::SetSelectable(_, false)
            )));
        assert!(reply.claim().is_none());
        let r = test.owner().wait(|r| !r.checked.is_empty());
        let o = r.one(Cmd::SetSelectable, "Unload");
        assert_eq!(
            (
                o.site().plugin,
                o.site().actor,
                o.site().instance,
                o.site().generation
            ),
            (id, client, original, Some(generation))
        );
        assert_eq!(o.thread, r.id("slot:0"));

        let context = test.context(
            1,
            1,
            r#"
(define (load config) (yinz-command (hash "Subscribe" (list "Timer"))))
(define (update event) (error "stale notification reached replacement"))
"#,
        );
        test.load(context).unwrap();
        test.bridge
            .plugin_replies(id, generation, vec![(client, event, Some(reply))], shutdown)
            .unwrap();
        test.settle(id);
        let map = test.bridge.plugin_map.lock().unwrap();
        let plugin = map.get_running_plugin(id, Some(client)).unwrap();
        assert!(!plugin.lock().unwrap().is_unavailable());
        drop(map);
        assert!(!instructions
            .try_iter()
            .any(|(instruction, _)| matches!(instruction, PluginInstruction::PluginFailed { .. })));
        drop(plugin);
        drop(test);
        let end = w.snapshot();
        end.clean();
        assert_eq!(end.checked.len(), 1);
        assert_eq!(end.one(Cmd::SetSelectable, "Unload"), o);
    }
}

#[test]
fn pipe_launch_focus_preserves_ui_ownership() {
    // A cold pipe floats a recipient that declares a pane; one that does not receives the
    // message headless, with no pane record at all.
    for (focus, declared) in [(false, true), (true, true), (false, false), (true, false)] {
        let mut test = TestBridge::new();
        let ui = ClientId::new(1);
        let cli = ClientId::new(2);
        test.bridge.add_client(ui).unwrap();
        let path = if declared {
            yinz_test_support::stage_sdk_peer(test._dirs[0].path(), "declared", "pane")
        } else {
            yinz_test_support::stage_sdk_peer(test._dirs[0].path(), "recipient", "")
        };
        let run = RunPluginOrAlias::RunPlugin(RunPlugin {
            location: RunPluginLocation::File(path),
            ..Default::default()
        });
        let recipients = test
            .bridge
            .get_or_load_plugins(
                run.clone(),
                Size::default(),
                None,
                false,
                true,
                None,
                None,
                None,
                Some(cli),
                None,
                focus,
                true,
            )
            .unwrap();
        let (id, owner) = recipients[0];
        assert_eq!(owner, Some(ui));
        let mut added = vec![];
        let mut paneless = vec![];
        for (instruction, _) in test.receiver::<ScreenInstruction>().try_iter() {
            match instruction {
                ScreenInstruction::AddPlugin(request) => {
                    let AddPluginRequest {
                        should_float: floating,
                        plugin_id: plugin,
                        start_suppressed: suppressed,
                        should_focus_plugin: focused,
                        client_id: client,
                        ..
                    } = *request;
                    added.push((floating, plugin, suppressed, focused, client))
                },
                ScreenInstruction::PluginPaneless { plugin_id, .. } => paneless.push(plugin_id),
                _ => {},
            }
        }
        if declared {
            assert_eq!(added, vec![(Some(true), id, false, Some(focus), Some(ui))]);
            assert!(paneless.is_empty());
        } else {
            assert!(added.is_empty(), "{added:?}");
            assert_eq!(paneless, vec![id]);
            assert_eq!(
                test.bridge.panes.lock().unwrap().surface(id),
                Some(Surface::Headless)
            );
        }
        // The loading entry is retained until the plugin thread handles completion.
        assert_eq!(
            test.bridge
                .get_or_load_plugins(
                    run,
                    Size::default(),
                    None,
                    false,
                    true,
                    None,
                    None,
                    None,
                    Some(cli),
                    None,
                    true,
                    true,
                )
                .unwrap()[0]
                .0,
            id
        );
        assert!(!test
            .receiver::<ScreenInstruction>()
            .try_iter()
            .any(|(i, _)| matches!(i, ScreenInstruction::AddPlugin(..))));
        test.settle(id);
    }
}

#[test]
fn plugin_url_query_uses_metadata_while_guest_is_locked() {
    let mut test = TestBridge::new();
    let context = test.peer_context(1, 1, "idle");
    let location = context.plugin_config.location.clone();
    test.load(context).unwrap();
    let id = PluginId::new(1);
    let plugin = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, None)
        .unwrap();
    let _guest = plugin.lock().unwrap();
    assert_eq!(
        test.bridge
            .get_plugin_ids_for_url(&location.display())
            .unwrap(),
        vec![id]
    );
    assert!(test
        .bridge
        .get_plugin_ids_for_url("file:/missing-plugin.scm")
        .unwrap()
        .is_empty());
    assert!(test
        .bridge
        .get_plugin_ids_for_url("unknown-alias")
        .unwrap_err()
        .contains("known alias"));
    assert!(test
        .bridge
        .get_plugin_ids_for_url("file:/unsupported.lua")
        .is_err());
}

fn lifecycle_request(
    operation: yinz_types::cli::PluginOperation,
    run: &RunPlugin,
) -> yinz_types::cli::PluginRequest {
    yinz_types::cli::PluginRequest {
        operation,
        target: Some(run.location.to_string()),
        configuration: None,
        fallback: Some(run.clone()),
        candidates: vec![],
        caller: None,
    }
}

#[test]
fn deferred_lifecycle_reload_keeps_empty_configuration_exact() {
    use yinz_types::cli::PluginOperation as Op;
    for outcome in ["loaded", "failed", "stopped"] {
        let mut test = TestBridge::new();
        let client = ClientId::new(1);
        let source =
            yinz_test_support::stage_sdk_peer(test._dirs[0].path(), "idle", "").join("plugin.kdl");
        let good = std::fs::read(&source).unwrap();
        let run = RunPlugin {
            location: RunPluginLocation::File(source.clone()),
            ..Default::default()
        };
        let mut start = lifecycle_request(Op::Start, &run);
        start.configuration = Some(BTreeMap::from([("setting".into(), "configured".into())]));
        let sibling = test.bridge.plugin_request(start, client).unwrap().plugins[0].id;
        test.finish_reload(sibling);
        let sibling_instance = test.instance_id(sibling, client);
        let sibling_load = test.bridge.load_ids[&sibling];
        if outcome == "failed" {
            fail_load(&source, false);
        }
        let mut start = lifecycle_request(Op::Start, &run);
        start.configuration = Some(BTreeMap::new());
        let id = test.bridge.plugin_request(start, client).unwrap().plugins[0].id;
        test.wait_for_executor(id);
        let old_load = test.bridge.load_ids[&id];
        // Hold completion notifications and the executor independently: the retry cannot
        // finish while we check which generation was scheduled by those notifications.
        let instructions: Vec<_> = test.receiver::<PluginInstruction>().try_iter().collect();
        let release = test.hold_executor(id);
        for _ in 0..2 {
            let mut reload = lifecycle_request(Op::Reload, &run);
            reload.configuration = Some(BTreeMap::new());
            assert_eq!(
                test.bridge.plugin_request(reload, client).unwrap().plugins[0].id,
                id
            );
        }
        assert_eq!(test.bridge.load_ids[&id], old_load);
        assert!(test.bridge.pending_plugin_reloads.is_empty());
        assert_eq!(test.bridge.pending_plugin_id_reloads, HashSet::from([id]));
        if outcome == "stopped" {
            let mut stop = lifecycle_request(Op::Stop, &run);
            stop.target = Some(format!("plugin_{id}"));
            test.bridge.plugin_request(stop, client).unwrap();
            assert!(test.bridge.pending_plugin_id_reloads.is_empty());
        }
        std::fs::write(&source, good).unwrap();
        let (shutdown, _) = tokio::sync::mpsc::channel(1);
        let mut failed = false;
        for (instruction, _) in instructions {
            match instruction {
                PluginInstruction::PluginFailed {
                    plugin_id,
                    load_id,
                    generation,
                    instance_id,
                    error,
                    failed_to_load,
                    ..
                } => {
                    assert_eq!(plugin_id, id);
                    failed = true;
                    test.bridge
                        .plugin_failed(
                            plugin_id,
                            load_id,
                            generation,
                            instance_id,
                            error,
                            failed_to_load,
                        )
                        .unwrap();
                },
                PluginInstruction::ApplyCachedEvents {
                    load_id,
                    plugin_ids,
                    done_receiving_permissions,
                } => {
                    test.bridge
                        .apply_cached_events_for_load(
                            load_id,
                            plugin_ids,
                            done_receiving_permissions,
                            shutdown.clone(),
                        )
                        .unwrap();
                },
                _ => {},
            }
        }
        assert_eq!(failed, outcome == "failed");
        assert!(test.bridge.pending_plugin_id_reloads.is_empty());
        assert_eq!(test.bridge.load_ids[&sibling], sibling_load);
        assert_eq!(test.instance_id(sibling, client), sibling_instance);
        release.send(()).unwrap();
        if outcome == "stopped" {
            assert!(!test.bridge.load_ids.contains_key(&id));
            assert!(test.bridge.run_plugin_of_plugin_id(id).is_none());
        } else {
            let replacement_load = test.bridge.load_ids[&id];
            assert_eq!(replacement_load, old_load + 1, "requests must coalesce");
            test.finish_reload(id);
            assert_eq!(test.bridge.load_ids[&id], replacement_load);
            assert!(test.bridge.loading_plugins.is_empty());
            assert!(test
                .bridge
                .plugin_map
                .lock()
                .unwrap()
                .get_running_plugin(id, Some(client))
                .is_some());
            test.bridge.unload_plugin(id).unwrap();
        }
        test.bridge.unload_plugin(sibling).unwrap();
    }
}

#[test]
fn plugin_status_bounds_only_the_outgoing_error() {
    use interprocess::os::unix::uds_local_socket::Stream;
    use std::os::unix::net::UnixStream;
    use yinz_ipc::ipc::{IpcSenderWithContext, ServerToClientMsg};
    use yinz_types::cli::{PluginOperation as Op, PluginState};

    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    let id = PluginId::new(1);
    let other = PluginId::new(2);
    for plugin in [id, other] {
        let context = test.peer_context(plugin.get(), 1, "load-error");
        test.load(context).unwrap_err();
    }
    let run = test.bridge.run_plugin_of_plugin_id(id).unwrap();
    let at_limit = "é".repeat(4096);
    test.bridge
        .latest_plugin_errors
        .insert(other, at_limit.clone());

    // Exercise JSON escaping, multibyte cuts and a trailing debug backtrace
    // with a local diagnostic, independent of worker admission limits.
    let cause = serde_json::from_value::<Vec<String>>(serde_json::json!("山🌊\n".repeat(7200)))
        .unwrap_err();
    let error = format!(
        "failed to start the script plugin at 'sample.scm'\n\nCaused by:\n    0: reading Steel worker names\n    1: {cause}\n\nStack backtrace:\n{}",
        "frame\n".repeat(500)
    );
    assert!(serde_json::to_vec(&error).unwrap().len() > 64 * 1024);
    test.bridge.latest_plugin_errors.insert(id, error.clone());
    let (socket, _peer) = UnixStream::pair().unwrap();
    let mut sender = IpcSenderWithContext::<ServerToClientMsg>::new(Stream::from(socket).into());
    for operation in [Op::List, Op::Inspect, Op::Stop] {
        let mut request = lifecycle_request(operation, &run);
        request.target = Some(format!("plugin_{id}"));
        let response = test.bridge.plugin_request(request, client).unwrap();
        if operation == Op::List {
            assert_eq!(response.plugins.len(), 2);
            let sibling = response.plugins.iter().find(|p| p.id == other).unwrap();
            assert_eq!(sibling.latest_error.as_ref(), Some(&at_limit));
        } else {
            assert_eq!(response.plugins.len(), 1);
        }
        let status = response.plugins.iter().find(|p| p.id == id).unwrap();
        if operation == Op::Stop {
            assert_eq!(status.state, PluginState::Stopped);
            assert!(test.bridge.run_plugin_of_plugin_id(id).is_none());
        } else {
            assert_eq!(status.state, PluginState::Failed);
            assert_eq!(test.bridge.latest_plugin_errors[&id], error);
        }
        let diagnostic = status.latest_error.as_deref().unwrap();
        assert!(diagnostic.len() <= 8192);
        assert!(diagnostic.contains("sample.scm"));
        assert!(diagnostic.contains("reading Steel worker names"));
        assert!(diagnostic.contains("invalid type: string"));
        assert!(diagnostic.contains("[elided]"));
        assert!(diagnostic.ends_with("expected a sequence"));

        // Encode the entire JSON-in-protobuf reply and stop before socket I/O.
        let message = ServerToClientMsg::PluginResponse {
            request_id: uuid::Uuid::new_v4().to_string(),
            result: Ok(response),
        };
        assert!(!sender
            .send_provisional_until(
                message,
                64 * 1024,
                Instant::now() + rv::default_timeout(),
                || false,
                None,
            )
            .unwrap());
    }
    test.bridge.unload_plugin(other).unwrap();
}

#[test]
fn stopping_a_plugin_leaves_pane_cleanup_to_the_unload_notification() {
    use yinz_types::cli::{PluginOperation, PluginState};
    let mut test = TestBridge::new();
    let context = test.peer_context(1, 1, "declared");
    let run = RunPlugin {
        location: context.plugin_config.location.clone(),
        ..Default::default()
    };
    test.load(context).unwrap();
    let screen = test.receiver::<ScreenInstruction>();
    let _ = screen.try_iter().count();

    let response = test
        .bridge
        .plugin_request(
            lifecycle_request(PluginOperation::Stop, &run),
            ClientId::new(1),
        )
        .unwrap();

    assert_eq!(response.plugins[0].state, PluginState::Stopped);
    let sent: Vec<_> = screen
        .try_iter()
        .map(|(instruction, _)| instruction)
        .collect();
    assert_eq!(
        sent.iter()
            .filter(
                |i| matches!(i, ScreenInstruction::PluginUnloaded(id) if *id == PluginId::new(1))
            )
            .count(),
        1
    );
    assert!(
        !sent
            .iter()
            .any(|i| matches!(i, ScreenInstruction::ClosePane(..))),
        "a second close removes the pane-tabs container's blank slot: {sent:?}"
    );
}

#[test]
fn background_lifecycle_deduplicates_pending_and_selects_configuration_exactly() {
    use yinz_types::cli::{PluginOperation as Op, PluginState};
    let mut test = TestBridge::new();
    let source =
        yinz_test_support::stage_sdk_peer(test._dirs[0].path(), "idle", "").join("plugin.kdl");
    let run = RunPlugin {
        location: RunPluginLocation::File(source.clone()),
        ..Default::default()
    };
    let client = ClientId::new(1);
    let mut start = lifecycle_request(Op::Start, &run);
    let mut shared = run.clone();
    shared.configuration.insert("shared", "true");
    start.candidates.push(shared.clone());
    let first = test
        .bridge
        .plugin_request(start.clone(), client)
        .unwrap()
        .plugins
        .remove(0);
    assert!(first.shared);
    assert_eq!(first.state, PluginState::Loading);
    assert_eq!(
        test.bridge.plugin_request(start, client).unwrap().plugins[0].id,
        first.id
    );
    assert_eq!(test.bridge.next_plugin_id, 1);
    test.finish_reload(first.id);
    let mut second = lifecycle_request(Op::Start, &run);
    second.configuration = Some(BTreeMap::new());
    let second = test.bridge.plugin_request(second, client).unwrap().plugins[0].id;
    assert_ne!(second, first.id);
    let error = test
        .bridge
        .plugin_request(lifecycle_request(Op::Reload, &run), client)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("ambiguous") && error.contains("shared"),
        "{error}"
    );
    let mut exact = lifecycle_request(Op::Reload, &run);
    exact.configuration = Some(shared.configuration.into_inner());
    assert_eq!(
        test.bridge.plugin_request(exact, client).unwrap().plugins[0].id,
        first.id
    );
    test.finish_reload(first.id);
    std::fs::remove_file(source).unwrap();
    let mut stop = lifecycle_request(Op::Stop, &run);
    stop.target = Some(format!("plugin_{}", first.id));
    assert_eq!(
        test.bridge
            .plugin_request(stop.clone(), client)
            .unwrap()
            .plugins[0]
            .state,
        PluginState::Stopped
    );
    stop.operation = Op::Reload;
    assert!(test
        .bridge
        .plugin_request(stop, client)
        .unwrap_err()
        .to_string()
        .contains("not loaded; use plugins start"));
    test.bridge.unload_plugin(second).unwrap();
}

#[test]
fn background_configuration_removal_respects_explicit_launches_and_stops() {
    let mut test = TestBridge::new();
    let source =
        yinz_test_support::stage_sdk_peer(test._dirs[0].path(), "idle", "").join("plugin.kdl");
    let run = RunPlugin {
        location: RunPluginLocation::File(source),
        ..Default::default()
    };
    let declarations = std::collections::BTreeSet::from([RunPluginOrAlias::RunPlugin(run.clone())]);
    let client = ClientId::new(1);
    test.bridge
        .reconcile_background_plugins(declarations.clone(), client)
        .unwrap();
    let id = PluginId::new(0);
    test.finish_reload(id);
    test.bridge
        .plugin_request(
            lifecycle_request(yinz_types::cli::PluginOperation::Stop, &run),
            client,
        )
        .unwrap();
    test.bridge
        .reconcile_background_plugins(declarations.clone(), client)
        .unwrap();
    assert_eq!(
        test.bridge.next_plugin_id, 1,
        "identical reconfiguration must not revive a stopped entry"
    );
    test.bridge
        .reconcile_background_plugins(Default::default(), client)
        .unwrap();
    test.bridge
        .reconcile_background_plugins(declarations, client)
        .unwrap();
    let id = test
        .bridge
        .plugin_request(
            lifecycle_request(yinz_types::cli::PluginOperation::Start, &run),
            client,
        )
        .unwrap()
        .plugins[0]
        .id;
    test.bridge
        .reconcile_background_plugins(Default::default(), client)
        .unwrap();
    assert!(
        test.bridge.run_plugin_of_plugin_id(id).is_some(),
        "explicit launch retains ownership"
    );
    test.bridge.unload_plugin(id).unwrap();
}

#[test]
fn background_permission_answers_cannot_grant_replacements_or_stopped_instances() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let client = ClientId::new(1);
    let context = test.context(1, 1, "(void)");
    test.load(context).unwrap();
    let instance = test.instance_id(id, client);
    let (shutdown, _receiver) = tokio::sync::mpsc::channel(1);
    test.bridge
        .request_permissions(
            id,
            instance,
            client,
            vec![PermissionType::RunCommands],
            shutdown.clone(),
        )
        .unwrap();
    let token = *test.bridge.permission_requests.keys().next().unwrap();
    test.bridge.reload_plugin_with_id(id).unwrap();
    test.finish_reload(id);
    let cache = test._dirs[0].path().join("permissions.kdl");
    test.bridge
        .answer_permissions(
            token,
            PermissionStatus::Granted,
            Some(cache.clone()),
            shutdown.clone(),
        )
        .unwrap();
    assert!(!cache.exists());
    let instance = test.instance_id(id, client);
    test.bridge
        .request_permissions(
            id,
            instance,
            client,
            vec![PermissionType::RunCommands],
            shutdown.clone(),
        )
        .unwrap();
    let token = *test.bridge.permission_requests.keys().next().unwrap();
    test.bridge.unload_plugin(id).unwrap();
    test.bridge
        .answer_permissions(
            token,
            PermissionStatus::Granted,
            Some(cache.clone()),
            shutdown,
        )
        .unwrap();
    assert!(!cache.exists());
    assert!(test.bridge.permission_requests.is_empty());
}

#[test]
fn background_identity_does_not_read_source_pipes() {
    let test = TestBridge::new();
    for name in ["source.scm", "source.ss", "source.sld"] {
        let path = test._dirs[0].path().join(name);
        // Opening a FIFO without a writer would block identity lookup indefinitely.
        nix::unistd::mkfifo(&path, nix::sys::stat::Mode::S_IRUSR).unwrap();
        let expected = path.canonicalize().unwrap();
        let run = RunPlugin {
            location: RunPluginLocation::File(path),
            ..Default::default()
        };
        assert_eq!(
            test.bridge.normalize_plugin(run).location,
            RunPluginLocation::File(expected)
        );
    }
}

#[test]
fn background_identity_resolves_script_paths_without_validating_source() {
    let mut test = TestBridge::new();
    let cwd = test._dirs[0].path().join("cwd");
    let plugins = test._dirs[0].path().join("plugins");
    let site = test._dirs[0].path().join("site");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&plugins).unwrap();
    std::fs::create_dir_all(&site).unwrap();
    test.bridge.user_plugin_dir = Some(plugins.clone());
    test.bridge.site_plugin_dir = Some(site.clone());
    let path = cwd.join("source.scm");
    let fallback = plugins.join("source.scm");
    let site_source = site.join("source.scm");
    std::fs::write(&site_source, [0xff]).unwrap();
    let run = RunPlugin {
        location: RunPluginLocation::File(path.clone()),
        relative_path: Some("source.scm".into()),
        ..Default::default()
    };
    assert_eq!(
        test.bridge.normalize_plugin(run.clone()).location,
        RunPluginLocation::File(site_source.canonicalize().unwrap())
    );
    std::fs::write(&fallback, [0xff]).unwrap();
    assert_eq!(
        test.bridge.normalize_plugin(run.clone()).location,
        RunPluginLocation::File(fallback.canonicalize().unwrap())
    );
    // A present declaration wins even when its contents cannot be loaded.
    std::fs::write(&path, [0xff]).unwrap();
    assert_eq!(
        test.bridge.normalize_plugin(run.clone()).location,
        RunPluginLocation::File(path.canonicalize().unwrap())
    );
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert_eq!(
        test.bridge.normalize_plugin(run.clone()).location,
        RunPluginLocation::File(path.canonicalize().unwrap())
    );
    std::fs::remove_dir(&path).unwrap();
    std::fs::remove_file(&fallback).unwrap();
    std::fs::create_dir(&fallback).unwrap();
    assert_eq!(
        test.bridge.normalize_plugin(run).location,
        RunPluginLocation::File(cwd.canonicalize().unwrap().join("source.scm"))
    );
}

#[test]
fn steel_location_cache_survives_url_spelling_and_deleted_symlinks() {
    use yinz_types::cli::PluginOperation as Op;
    let mut test = TestBridge::new();
    let source = test._dirs[0].path().join("space #%.scm");
    std::fs::write(&source, "(void)").unwrap();
    let link = test._dirs[0].path().join("linked.scm");
    std::os::unix::fs::symlink(&source, &link).unwrap();
    let run = RunPlugin {
        location: RunPluginLocation::File(link.clone()),
        ..Default::default()
    };
    let declarations = std::collections::BTreeSet::from([RunPluginOrAlias::RunPlugin(run.clone())]);
    let client = ClientId::new(1);
    test.bridge
        .reconcile_background_plugins(declarations, client)
        .unwrap();
    let url = url::Url::from_file_path(&source).unwrap();
    let encoded = yinz_runtime::plugin_location::run_plugin_from_url(url.as_str()).unwrap();
    let first = test
        .bridge
        .plugin_request(lifecycle_request(Op::Start, &encoded), client)
        .unwrap()
        .plugins[0]
        .id;
    assert_eq!(test.bridge.next_plugin_id, 1);
    test.bridge.reload_plugin(&encoded).unwrap();
    test.finish_reload(first);
    test.finish_reload(first);
    assert!(test.bridge.pending_plugin_reloads.is_empty());
    assert_eq!(
        test.bridge.run_plugin_of_plugin_id(first).unwrap().location,
        RunPluginLocation::File(source.canonicalize().unwrap())
    );
    assert_eq!(
        test.bridge
            .run_plugin_of_plugin_id(first)
            .unwrap()
            .declared_path,
        Some(link.clone())
    );
    std::fs::remove_file(&link).unwrap();
    std::fs::remove_file(&source).unwrap();
    for (target, url) in [
        (&run, url::Url::from_file_path(&link).unwrap()),
        (&encoded, url),
    ] {
        assert_eq!(
            test.bridge.get_plugin_ids_for_url(url.as_str()).unwrap(),
            vec![first]
        );
        assert_eq!(
            test.bridge.instances_for_run(target),
            vec![(first, Some(client))]
        );
    }
    assert_eq!(
        test.bridge
            .plugin_request(lifecycle_request(Op::Inspect, &run), client)
            .unwrap()
            .plugins[0]
            .id,
        first
    );
    test.bridge
        .plugin_request(lifecycle_request(Op::Stop, &run), client)
        .unwrap();
    assert!(test
        .bridge
        .plugin_request(lifecycle_request(Op::Inspect, &encoded), client)
        .unwrap()
        .plugins
        .is_empty());
}

#[test]
fn steel_location_cache_resolves_repointed_symlink_after_last_stop() {
    use yinz_types::cli::{PluginOperation as Op, PluginState};
    let mut test = TestBridge::new();
    let first = test._dirs[0].path().join("a.scm");
    let second = test._dirs[0].path().join("b.scm");
    for source in [&first, &second] {
        std::fs::write(source, "(void)").unwrap();
    }
    let link = test._dirs[0].path().join("link.scm");
    std::os::unix::fs::symlink(&first, &link).unwrap();
    let run = RunPlugin {
        location: RunPluginLocation::File(link.clone()),
        ..Default::default()
    };
    let client = ClientId::new(1);
    // A stopped configured declaration must not retain the old source identity.
    test.bridge
        .reconcile_background_plugins(
            std::collections::BTreeSet::from([RunPluginOrAlias::RunPlugin(run.clone())]),
            client,
        )
        .unwrap();
    test.finish_reload(PluginId::new(0));
    test.bridge
        .plugin_request(lifecycle_request(Op::Stop, &run), client)
        .unwrap();
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&second, &link).unwrap();
    let status = test
        .bridge
        .plugin_request(lifecycle_request(Op::Start, &run), client)
        .unwrap()
        .plugins
        .remove(0);
    let canonical = second.canonicalize().unwrap();
    let url = url::Url::from_file_path(&canonical).unwrap().to_string();
    assert_eq!(status.location, url);
    assert_eq!(status.state, PluginState::Loading);
    test.finish_reload(status.id);
    let status = test
        .bridge
        .plugin_request(lifecycle_request(Op::Inspect, &run), client)
        .unwrap()
        .plugins
        .remove(0);
    assert_eq!(status.location, url);
    assert_eq!(status.state, PluginState::Running);

    let instance = test.instance_id(status.id, client);
    let (shutdown, _receiver) = tokio::sync::mpsc::channel(1);
    test.bridge
        .request_permissions(
            status.id,
            instance,
            client,
            vec![PermissionType::RunCommands],
            shutdown,
        )
        .unwrap();
    assert!(test
        .receiver::<ScreenInstruction>()
        .try_iter()
        .any(|(instruction, _)| {
            matches!(instruction, ScreenInstruction::RequestPluginPermissions(id, permission)
            if id == status.id && permission.name == canonical.to_string_lossy())
        }));
    let resolved = RunPlugin {
        location: RunPluginLocation::File(canonical),
        ..Default::default()
    };
    let reloaded = test
        .bridge
        .plugin_request(lifecycle_request(Op::Reload, &resolved), client)
        .unwrap();
    assert_eq!(reloaded.plugins[0].id, status.id);
    assert_eq!(reloaded.plugins[0].location, url);
    test.finish_reload(status.id);
    let stopped = test
        .bridge
        .plugin_request(lifecycle_request(Op::Stop, &resolved), client)
        .unwrap();
    assert_eq!(stopped.plugins[0].id, status.id);
    assert_eq!(stopped.plugins[0].location, url);
    assert_eq!(stopped.plugins[0].state, PluginState::Stopped);
}

#[test]
fn steel_location_cache_refreshes_retargeted_symlink_after_successful_reload() {
    use yinz_types::cli::PluginOperation as Op;
    for (parsed, fail_first) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut test = TestBridge::new();
        let first = test._dirs[0].path().join("a.scm");
        let second = test._dirs[0].path().join("b.scm");
        for source in [&first, &second] {
            std::fs::write(source, "(void)").unwrap();
        }
        let link = test._dirs[0].path().join("link.scm");
        std::os::unix::fs::symlink(&first, &link).unwrap();
        let mut run = RunPlugin {
            location: RunPluginLocation::File(link.clone()),
            ..Default::default()
        };
        let declaration = run.clone();
        let url = Url::from_file_path(&link).unwrap();
        if parsed {
            run = yinz_runtime::plugin_location::run_plugin_from_url(url.as_str()).unwrap();
        }
        let client = ClientId::new(1);
        let id = test
            .bridge
            .plugin_request(lifecycle_request(Op::Start, &run), client)
            .unwrap()
            .plugins[0]
            .id;
        test.finish_reload(id);
        let original = RunPluginLocation::File(first.canonicalize().unwrap());
        let replacement = RunPluginLocation::File(second.canonicalize().unwrap());
        let mut sibling = RunPlugin {
            location: original.clone(),
            ..Default::default()
        };
        sibling.configuration.insert("setting", "sibling");
        let mut start = lifecycle_request(Op::Start, &sibling);
        start.configuration = Some(sibling.configuration.clone().into_inner());
        let sibling_id = test.bridge.plugin_request(start, client).unwrap().plugins[0].id;
        test.finish_reload(sibling_id);
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&second, &link).unwrap();
        if parsed {
            run = yinz_runtime::plugin_location::run_plugin_from_url(url.as_str()).unwrap();
            assert_eq!(run.location, replacement);
            let next_id = test.bridge.next_plugin_id;
            for operation in [Op::Inspect, Op::Start] {
                let response = test
                    .bridge
                    .plugin_request(lifecycle_request(operation, &run), client)
                    .unwrap();
                assert_eq!(response.plugins.len(), 1);
                assert_eq!(response.plugins[0].id, id);
            }
            assert_eq!(test.bridge.next_plugin_id, next_id);
        }

        if fail_first {
            std::fs::write(&second, "(define (load config) (error \"retry\"))").unwrap();
            if parsed {
                test.bridge
                    .plugin_request(lifecycle_request(Op::Reload, &run), client)
                    .unwrap();
            } else {
                test.bridge.reload_plugin_with_id(id).unwrap();
            }
            test.finish_reload(id);
            assert!(test
                .bridge
                .plugin_map
                .lock()
                .unwrap()
                .get_running_plugin(id, None)
                .is_none());
            assert_eq!(
                test.bridge.normalize_plugin(declaration.clone()).location,
                original
            );
            std::fs::write(&second, "(void)").unwrap();
        }

        if parsed {
            test.bridge
                .plugin_request(lifecycle_request(Op::Reload, &run), client)
                .unwrap();
        } else {
            test.bridge.reload_plugin_with_id(id).unwrap();
        }
        test.finish_reload(id);
        for _ in 0..2 {
            assert_eq!(
                test.bridge.normalize_plugin(run.clone()).location,
                replacement
            );
            assert_eq!(
                test.bridge.normalize_plugin(sibling.clone()).location,
                original
            );
            assert_eq!(
                test.bridge
                    .loaded_plugin_identity(sibling_id, sibling.clone())
                    .location,
                original
            );
            let loaded = test.bridge.run_plugin_of_plugin_id(id).unwrap();
            assert_eq!(loaded.location, replacement);
            assert_eq!(loaded.declared_path, Some(link.clone()));
            let next_id = test.bridge.next_plugin_id;
            for operation in [Op::Inspect, Op::Start, Op::Reload] {
                let response = test
                    .bridge
                    .plugin_request(lifecycle_request(operation, &run), client)
                    .unwrap();
                assert_eq!(response.plugins.len(), 1);
                assert_eq!(response.plugins[0].id, id);
            }
            assert_eq!(test.bridge.next_plugin_id, next_id);
            test.finish_reload(id);
        }
        let stopped = test
            .bridge
            .plugin_request(lifecycle_request(Op::Stop, &run), client)
            .unwrap();
        assert_eq!(stopped.plugins[0].id, id);
        assert!(test.bridge.run_plugin_of_plugin_id(id).is_none());
        assert_eq!(
            test.bridge
                .loaded_plugin_identity(sibling_id, sibling)
                .location,
            original
        );
        test.bridge.unload_plugin(sibling_id).unwrap();
    }
}

#[test]
fn steel_location_cache_mapping_survives_other_retained_identities() {
    use yinz_types::cli::PluginOperation as Op;
    for state in ["running", "loading", "retry"] {
        let mut test = TestBridge::new();
        let source = test._dirs[0].path().join("source.scm");
        std::fs::write(&source, "(void)").unwrap();
        let link = test._dirs[0].path().join("link.scm");
        std::os::unix::fs::symlink(&source, &link).unwrap();
        let run = RunPlugin {
            location: RunPluginLocation::File(link.clone()),
            ..Default::default()
        };
        let client = ClientId::new(1);
        let first = test
            .bridge
            .plugin_request(lifecycle_request(Op::Start, &run), client)
            .unwrap()
            .plugins[0]
            .id;
        test.finish_reload(first);
        let mut sibling = RunPlugin {
            location: RunPluginLocation::File(source.canonicalize().unwrap()),
            ..Default::default()
        };
        sibling.configuration.insert("setting", "sibling");
        let second = PluginId::new(test.bridge.next_plugin_id);
        if state == "loading" {
            // Keep only the loading entry, before any runtime or retry metadata exists.
            test.bridge
                .loading_plugins
                .insert((second, sibling.clone()));
        } else {
            let mut start = lifecycle_request(Op::Start, &sibling);
            start.configuration = Some(sibling.configuration.clone().into_inner());
            assert_eq!(
                test.bridge.plugin_request(start, client).unwrap().plugins[0].id,
                second
            );
            test.finish_reload(second);
            if state == "retry" {
                std::fs::write(&source, "(define (load config) (error \"retry\"))").unwrap();
                test.bridge.reload_plugin_with_id(second).unwrap();
                test.finish_reload(second);
                let map = test.bridge.plugin_map.lock().unwrap();
                assert!(map.get_running_plugin(second, None).is_none());
                assert!(map.run_plugin_of_plugin_id(second).is_some());
            }
        }
        std::fs::remove_file(&link).unwrap();
        test.bridge.unload_plugin(first).unwrap();
        assert_eq!(
            test.bridge.normalize_plugin(run.clone()).location,
            sibling.location,
            "{state}"
        );
        test.bridge.unload_plugin(second).unwrap();
        assert!(
            !test
                .bridge
                .resolved_plugin_locations
                .contains_key(&run.location),
            "{state}"
        );
    }
}

fn background_peer(test: &TestBridge, name: &str) -> PathBuf {
    let path = yinz_test_support::stage_sdk_peer(test._dirs[0].path(), name, "").join("plugin.kdl");
    std::fs::write(&path, "runner \"exec\"\ncommand \"./peer\" \"idle\"\n").unwrap();
    path
}

#[test]
fn background_identity_survives_url_spelling_and_deleted_symlinks() {
    use yinz_types::cli::PluginOperation as Op;
    let mut test = TestBridge::new();
    let source = background_peer(&test, "space #%");
    let link = test._dirs[0].path().join("linked/plugin.kdl");
    std::os::unix::fs::symlink(source.parent().unwrap(), link.parent().unwrap()).unwrap();
    let run = RunPlugin {
        location: RunPluginLocation::File(link.clone()),
        ..Default::default()
    };
    let declarations = std::collections::BTreeSet::from([RunPluginOrAlias::RunPlugin(run.clone())]);
    let client = ClientId::new(1);
    test.bridge
        .reconcile_background_plugins(declarations, client)
        .unwrap();
    let url = url::Url::from_file_path(&source).unwrap();
    let encoded = yinz_runtime::plugin_location::run_plugin_from_url(url.as_str()).unwrap();
    let first = test
        .bridge
        .plugin_request(lifecycle_request(Op::Start, &encoded), client)
        .unwrap()
        .plugins[0]
        .id;
    assert_eq!(test.bridge.next_plugin_id, 1);
    test.bridge.reload_plugin(&encoded).unwrap();
    test.finish_reload(first);
    test.finish_reload(first);
    assert!(test.bridge.pending_plugin_reloads.is_empty());
    assert_eq!(
        test.bridge.run_plugin_of_plugin_id(first).unwrap().location,
        RunPluginLocation::File(source.canonicalize().unwrap())
    );
    assert_eq!(
        test.bridge
            .run_plugin_of_plugin_id(first)
            .unwrap()
            .declared_path,
        Some(link.clone())
    );
    for (target, url) in [
        (&run, url::Url::from_file_path(&link).unwrap()),
        (&encoded, url),
    ] {
        assert_eq!(
            test.bridge.get_plugin_ids_for_url(url.as_str()).unwrap(),
            vec![first]
        );
        assert_eq!(
            test.bridge.instances_for_run(target),
            vec![(first, Some(client))]
        );
    }
    std::fs::remove_file(link.parent().unwrap()).unwrap();
    std::fs::remove_file(&source).unwrap();
    let by_id = |op| {
        let mut request = lifecycle_request(op, &run);
        request.target = Some(format!("plugin_{first}"));
        request
    };
    assert_eq!(
        test.bridge
            .loaded_plugin_identity(first, run.clone())
            .location,
        encoded.location
    );
    assert_eq!(
        test.bridge
            .plugin_request(by_id(Op::Inspect), client)
            .unwrap()
            .plugins[0]
            .id,
        first
    );
    test.bridge.plugin_request(by_id(Op::Stop), client).unwrap();
    assert!(test
        .bridge
        .plugin_request(lifecycle_request(Op::Inspect, &encoded), client)
        .unwrap()
        .plugins
        .is_empty());
}

#[test]
fn background_identity_resolves_repointed_symlink_after_last_stop() {
    use yinz_types::cli::{PluginOperation as Op, PluginState};
    let mut test = TestBridge::new();
    let first = background_peer(&test, "a");
    let second = background_peer(&test, "b");
    std::fs::write(
        &second,
        "runner \"exec\"\ncommand \"./peer\" \"idle\"\npermissions \"ReadApplicationState\"\n",
    )
    .unwrap();
    let link = test._dirs[0].path().join("link/plugin.kdl");
    std::os::unix::fs::symlink(first.parent().unwrap(), link.parent().unwrap()).unwrap();
    let run = RunPlugin {
        location: RunPluginLocation::File(link.clone()),
        ..Default::default()
    };
    let client = ClientId::new(1);
    // A stopped configured declaration must not retain the old source identity.
    test.bridge
        .reconcile_background_plugins(
            std::collections::BTreeSet::from([RunPluginOrAlias::RunPlugin(run.clone())]),
            client,
        )
        .unwrap();
    test.finish_reload(PluginId::new(0));
    test.bridge
        .plugin_request(lifecycle_request(Op::Stop, &run), client)
        .unwrap();
    std::fs::remove_file(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(second.parent().unwrap(), link.parent().unwrap()).unwrap();
    let status = test
        .bridge
        .plugin_request(lifecycle_request(Op::Start, &run), client)
        .unwrap()
        .plugins
        .remove(0);
    let canonical = second.canonicalize().unwrap();
    let url = url::Url::from_file_path(&canonical).unwrap().to_string();
    assert_eq!(status.location, url);
    assert_eq!(status.state, PluginState::Loading);
    test.finish_reload(status.id);
    let status = test
        .bridge
        .plugin_request(lifecycle_request(Op::Inspect, &run), client)
        .unwrap()
        .plugins
        .remove(0);
    assert_eq!(status.location, url);
    assert_eq!(status.state, PluginState::Running);

    let map = test.bridge.plugin_map.lock().unwrap();
    let plugin = map.get_running_plugin(status.id, Some(client)).unwrap();
    assert_eq!(
        plugin.lock().unwrap().env().plugin_config.location,
        RunPluginLocation::File(canonical.clone())
    );
    assert_eq!(
        plugin
            .lock()
            .unwrap()
            .env()
            .permissions
            .lock()
            .unwrap()
            .as_ref(),
        Some(&HashSet::from([PermissionType::ReadApplicationState]))
    );
    drop(map);
    let resolved = RunPlugin {
        location: RunPluginLocation::File(canonical),
        ..Default::default()
    };
    let reloaded = test
        .bridge
        .plugin_request(lifecycle_request(Op::Reload, &resolved), client)
        .unwrap();
    assert_eq!(reloaded.plugins[0].id, status.id);
    assert_eq!(reloaded.plugins[0].location, url);
    test.finish_reload(status.id);
    let stopped = test
        .bridge
        .plugin_request(lifecycle_request(Op::Stop, &resolved), client)
        .unwrap();
    assert_eq!(stopped.plugins[0].id, status.id);
    assert_eq!(stopped.plugins[0].location, url);
    assert_eq!(stopped.plugins[0].state, PluginState::Stopped);
}

#[test]
fn background_identity_refreshes_retargeted_symlink_after_successful_reload() {
    use yinz_types::cli::PluginOperation as Op;
    for (parsed, fail_first) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut test = TestBridge::new();
        let first = background_peer(&test, "a");
        let second = background_peer(&test, "b");
        let link = test._dirs[0].path().join("link/plugin.kdl");
        std::os::unix::fs::symlink(first.parent().unwrap(), link.parent().unwrap()).unwrap();
        let mut run = RunPlugin {
            location: RunPluginLocation::File(link.clone()),
            ..Default::default()
        };
        let initial_owner = yinz_types::input::plugins::native_key("yinz-manifest", &first);
        let url = Url::from_file_path(&link).unwrap();
        if parsed {
            run = yinz_runtime::plugin_location::run_plugin_from_url(url.as_str()).unwrap();
        }
        let client = ClientId::new(1);
        let id = test
            .bridge
            .plugin_request(lifecycle_request(Op::Start, &run), client)
            .unwrap()
            .plugins[0]
            .id;
        test.finish_reload(id);
        let original = RunPluginLocation::File(first.canonicalize().unwrap());
        let replacement = RunPluginLocation::File(second.canonicalize().unwrap());
        let mut sibling = RunPlugin {
            location: original.clone(),
            ..Default::default()
        };
        sibling.configuration.insert("setting", "sibling");
        let mut start = lifecycle_request(Op::Start, &sibling);
        start.configuration = Some(sibling.configuration.clone().into_inner());
        let sibling_id = test.bridge.plugin_request(start, client).unwrap().plugins[0].id;
        test.finish_reload(sibling_id);
        {
            let next_id = test.bridge.next_plugin_id;
            for operation in [Op::Inspect, Op::Start] {
                let mut request = lifecycle_request(operation, &run);
                request.configuration = Some(BTreeMap::new());
                let response = test.bridge.plugin_request(request, client).unwrap();
                assert_eq!(response.plugins.len(), 1);
                assert_eq!(response.plugins[0].id, id);
            }
            assert_eq!(test.bridge.next_plugin_id, next_id);
        }

        std::fs::remove_file(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(second.parent().unwrap(), link.parent().unwrap()).unwrap();
        let reload = |target: &RunPlugin| {
            let mut req = lifecycle_request(Op::Reload, target);
            req.configuration = Some(BTreeMap::new());
            req
        };
        let current = RunPlugin {
            location: original.clone(),
            ..Default::default()
        };
        if parsed {
            run = yinz_runtime::plugin_location::run_plugin_from_url(url.as_str()).unwrap();
            assert_eq!(run.location, replacement);
        }
        if fail_first {
            let good = std::fs::read(&second).unwrap();
            fail_load(&second, false);
            if parsed {
                test.bridge
                    .plugin_request(reload(&current), client)
                    .unwrap();
            } else {
                test.bridge.reload_plugin_with_id(id).unwrap();
            }
            test.finish_failed_reload(id);
            assert!(test
                .bridge
                .plugin_map
                .lock()
                .unwrap()
                .get_running_plugin(id, None)
                .is_none());
            assert_eq!(
                test.bridge
                    .run_plugin_of_plugin_id(id)
                    .unwrap()
                    .declared_path,
                Some(link.clone())
            );
            assert_eq!(
                test.bridge
                    .plugin_map
                    .lock()
                    .unwrap()
                    .reload_metadata(id)
                    .unwrap()
                    .data_owner
                    .as_str(),
                initial_owner
            );
            std::fs::write(&second, good).unwrap();
        }

        if parsed {
            test.bridge
                .plugin_request(reload(if fail_first { &run } else { &current }), client)
                .unwrap();
        } else {
            test.bridge.reload_plugin_with_id(id).unwrap();
        }
        test.finish_reload(id);
        for _ in 0..2 {
            assert_eq!(
                test.bridge.normalize_plugin(run.clone()).location,
                replacement
            );
            assert_eq!(
                test.bridge.normalize_plugin(sibling.clone()).location,
                original
            );
            assert_eq!(
                test.bridge
                    .loaded_plugin_identity(sibling_id, sibling.clone())
                    .location,
                original
            );
            let loaded = test.bridge.run_plugin_of_plugin_id(id).unwrap();
            assert_eq!(loaded.location, replacement);
            assert_eq!(loaded.declared_path, Some(link.clone()));
            let next_id = test.bridge.next_plugin_id;
            for operation in [Op::Inspect, Op::Start, Op::Reload] {
                let response = test
                    .bridge
                    .plugin_request(lifecycle_request(operation, &run), client)
                    .unwrap();
                assert_eq!(response.plugins.len(), 1);
                assert_eq!(response.plugins[0].id, id);
            }
            assert_eq!(test.bridge.next_plugin_id, next_id);
            test.finish_reload(id);
        }
        let stopped = test
            .bridge
            .plugin_request(lifecycle_request(Op::Stop, &run), client)
            .unwrap();
        assert_eq!(stopped.plugins[0].id, id);
        assert!(test.bridge.run_plugin_of_plugin_id(id).is_none());
        assert_eq!(
            test.bridge
                .loaded_plugin_identity(sibling_id, sibling)
                .location,
            original
        );
        test.bridge.unload_plugin(sibling_id).unwrap();
    }
}

#[test]
fn background_identity_mapping_survives_other_retained_identities() {
    use yinz_types::cli::PluginOperation as Op;
    for state in ["running", "loading", "retry"] {
        let mut test = TestBridge::new();
        let source = background_peer(&test, "source");
        let link = test._dirs[0].path().join("link/plugin.kdl");
        std::os::unix::fs::symlink(source.parent().unwrap(), link.parent().unwrap()).unwrap();
        let run = RunPlugin {
            location: RunPluginLocation::File(link.clone()),
            ..Default::default()
        };
        let client = ClientId::new(1);
        let first = test
            .bridge
            .plugin_request(lifecycle_request(Op::Start, &run), client)
            .unwrap()
            .plugins[0]
            .id;
        test.finish_reload(first);
        let mut sibling = RunPlugin {
            location: RunPluginLocation::File(source.canonicalize().unwrap()),
            ..Default::default()
        };
        sibling.configuration.insert("setting", "sibling");
        let second = PluginId::new(test.bridge.next_plugin_id);
        if state == "loading" {
            // Keep only the loading entry, before any runtime or retry metadata exists.
            test.bridge
                .loading_plugins
                .insert((second, sibling.clone()));
        } else {
            let mut start = lifecycle_request(Op::Start, &sibling);
            start.configuration = Some(sibling.configuration.clone().into_inner());
            assert_eq!(
                test.bridge.plugin_request(start, client).unwrap().plugins[0].id,
                second
            );
            test.finish_reload(second);
            if state == "retry" {
                fail_load(&source, false);
                test.bridge.reload_plugin_with_id(second).unwrap();
                test.finish_failed_reload(second);
                let map = test.bridge.plugin_map.lock().unwrap();
                assert!(map.get_running_plugin(second, None).is_none());
                assert!(map.run_plugin_of_plugin_id(second).is_some());
            }
        }
        std::fs::remove_file(link.parent().unwrap()).unwrap();
        test.bridge.unload_plugin(first).unwrap();
        let retained = test
            .bridge
            .run_plugin_of_loading_plugin_id(second)
            .cloned()
            .or_else(|| test.bridge.run_plugin_of_plugin_id(second))
            .unwrap();
        assert_eq!(retained.location, sibling.location, "{state}");
        test.bridge.unload_plugin(second).unwrap();
        assert!(test
            .bridge
            .run_plugin_of_loading_plugin_id(second)
            .is_none());
        assert!(test.bridge.run_plugin_of_plugin_id(second).is_none());
    }
}

#[test]
fn background_permissions_coalesce_an_identity_and_retire_only_removed_instances() {
    let mut test = TestBridge::new();
    let first = test.context(1, 1, "(void)");
    let config = first.plugin_config.clone();
    test.load(first).unwrap();
    let mut second = test.context(2, 2, "(void)");
    second.plugin_config = config;
    test.load(second).unwrap();
    let (shutdown, _receiver) = tokio::sync::mpsc::channel(1);
    for (id, client) in [
        (PluginId::new(1), ClientId::new(1)),
        (PluginId::new(2), ClientId::new(2)),
    ] {
        let instance = test.instance_id(id, client);
        test.bridge
            .request_permissions(
                id,
                instance,
                client,
                vec![PermissionType::RunCommands],
                shutdown.clone(),
            )
            .unwrap();
    }
    assert_eq!(test.bridge.permission_requests.len(), 1);
    let token = *test.bridge.permission_requests.keys().next().unwrap();
    test.bridge.unload_plugin(PluginId::new(1)).unwrap();
    assert_eq!(test.bridge.permission_requests.len(), 1);
    test.bridge
        .answer_permissions(
            token,
            PermissionStatus::Granted,
            Some(test._dirs[0].path().join("permissions.kdl")),
            shutdown,
        )
        .unwrap();
    assert!(test.bridge.permission_requests.is_empty());
    let map = test.bridge.plugin_map.lock().unwrap();
    let runtime = map
        .get_running_plugin(PluginId::new(2), Some(ClientId::new(2)))
        .unwrap();
    assert!(runtime
        .lock()
        .unwrap()
        .env()
        .permissions
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .contains(&PermissionType::RunCommands));
}

#[test]
fn permission_callbacks_wait_for_cache_persistence() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let client = ClientId::new(1);
    let context = test.context(
        1,
        1,
        r#"
(yinz-declare-pane)
(define (update event) #t)
(define (render rows columns) "size permission callback;")
"#,
    );
    test.load(context).unwrap();
    let instance = test.instance_id(id, client);
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge
        .request_permissions(
            id,
            instance,
            client,
            vec![PermissionType::RunCommands],
            shutdown.clone(),
        )
        .unwrap();
    let token = *test.bridge.permission_requests.keys().next().unwrap();
    let cache = test._dirs[0].path().join("permissions.kdl");
    let lock_path = cache.with_added_extension("lock");
    let screen = test.receiver::<ScreenInstruction>();
    screen.try_iter().for_each(drop);
    let (locked, ready) = std::sync::mpsc::channel();
    let blocker = std::thread::spawn(move || {
        let lock = std::fs::File::create(lock_path).unwrap();
        lock.lock().unwrap();
        locked.send(()).unwrap();
        // A cache lock can outlast a synchronous host query's one-second deadline.
        let deadline = std::time::Instant::now() + rv::remaining(std::time::Duration::from_secs(2));
        let mut callback_before_save = false;
        while let Ok((instruction, _)) = screen.recv_deadline(deadline) {
            if matches!(instruction, ScreenInstruction::PluginBytes(_)) {
                callback_before_save = true;
                break;
            }
        }
        lock.unlock().unwrap();
        callback_before_save
    });
    ready.recv_timeout(rv::default_timeout()).unwrap();
    test.bridge
        .answer_permissions(token, PermissionStatus::Granted, Some(cache), shutdown)
        .unwrap();
    test.settle(id);
    assert!(
        !blocker.join().unwrap(),
        "callback ran while its permission save blocked the plugin thread"
    );
    assert_eq!(frames(&mut test, id), ["size permission callback"]);
}

#[test]
fn background_storage_preserves_initial_owner_on_reload() {
    use yinz_types::plugin_data::{AttrDef, EntityDef, FetchRequest, Mutation};
    for case in ["absolute", "relative", "url", "url-retry"] {
        let mut test = TestBridge::new();
        let cwd = std::env::current_dir().unwrap();
        let dir = tempfile::tempdir_in(&cwd).unwrap();
        let source = yinz_test_support::stage_sdk_peer(
            dir.path(),
            "storage",
            "pane\npermissions \"PluginData\"",
        )
        .join("plugin.kdl");
        let alias = dir.path().join("current");
        let link = alias.join("plugin.kdl");
        std::os::unix::fs::symlink(source.parent().unwrap(), &alias).unwrap();
        let mut run = RunPlugin {
            location: RunPluginLocation::File(if case == "relative" {
                link.strip_prefix(&cwd).unwrap().to_path_buf()
            } else {
                link.clone()
            }),
            ..Default::default()
        };
        let parsed = case.starts_with("url");
        if parsed {
            run = yinz_runtime::plugin_location::run_plugin_from_url(
                Url::from_file_path(&link).unwrap().as_str(),
            )
            .unwrap();
        }
        let mut reloaded_source = source.clone();
        let owner = yinz_types::input::plugins::native_key("yinz-manifest", &source);
        let namespace = yinz_storage::plugin_data_store::private_namespace(&owner);
        let store = test.bridge.data_access.plugin_data();
        store
            .define_entity(
                &namespace,
                &owner,
                &EntityDef::new("item", 1).attr(AttrDef::text("text")),
                false,
            )
            .unwrap();
        store
            .apply(
                &namespace,
                &[Mutation::put("item").uid("row").set("text", "seed").build()],
            )
            .unwrap();
        let client = ClientId::new(1);
        let (id, _) = test
            .bridge
            .load_plugin(
                &Some(run.clone()),
                None,
                Size { rows: 5, cols: 40 },
                None,
                false,
                Some(client),
                shown(),
            )
            .unwrap();
        for expected in ["size seed!", "size seed!!"] {
            test.finish_reload(id);
            let loaded = test.bridge.run_plugin_of_plugin_id(id).unwrap();
            assert_eq!(
                loaded.location,
                RunPluginLocation::File(reloaded_source.canonicalize().unwrap())
            );
            assert_eq!(
                loaded.declared_path,
                PluginConfig::from_run_plugin(&run).map(|config| config.path)
            );
            assert_eq!(
                test.bridge
                    .get_plugin_ids_for_url(
                        &RunPluginLocation::File(reloaded_source.clone()).display()
                    )
                    .unwrap(),
                vec![id]
            );
            assert_eq!(
                test.bridge
                    .plugin_map
                    .lock()
                    .unwrap()
                    .reload_metadata(id)
                    .unwrap()
                    .data_owner
                    .as_str(),
                owner
            );
            test.settle(id);
            assert!(frames(&mut test, id).iter().any(|frame| frame == expected));
            if expected == "size seed!" {
                if parsed {
                    let other = dir.path().join("other");
                    std::fs::create_dir(&other).unwrap();
                    reloaded_source = yinz_test_support::stage_sdk_peer(
                        &other,
                        "storage",
                        "pane\npermissions \"PluginData\"",
                    )
                    .join("plugin.kdl");
                    std::fs::remove_file(&alias).unwrap();
                    std::os::unix::fs::symlink(reloaded_source.parent().unwrap(), &alias).unwrap();
                    if case == "url-retry" {
                        fail_load(&reloaded_source, true);
                        test.bridge.reload_plugin_with_id(id).unwrap();
                        test.finish_failed_reload(id);
                        assert!(test
                            .bridge
                            .plugin_map
                            .lock()
                            .unwrap()
                            .get_running_plugin(id, None)
                            .is_none());
                        let rows = test
                            .bridge
                            .data_access
                            .plugin_data()
                            .fetch(&namespace, &FetchRequest::entity("item"))
                            .unwrap();
                        assert_eq!(rows.rows.len(), 1);
                        assert!(rows.rows[0]
                            .contains(&yinz_types::plugin_data::DataValue::Text("seed!".into())));
                        std::fs::copy(&source, &reloaded_source).unwrap();
                    }
                }
                test.bridge.reload_plugin_with_id(id).unwrap();
            }
        }
        let rows = test
            .bridge
            .data_access
            .plugin_data()
            .fetch(&namespace, &FetchRequest::entity("item"))
            .unwrap();
        assert_eq!(rows.rows.len(), 1);
        let text = rows
            .columns
            .iter()
            .position(|column| column == "text")
            .unwrap();
        assert_eq!(
            rows.rows[0][text],
            yinz_types::plugin_data::DataValue::Text("seed!!".into())
        );
        test.bridge.unload_plugin(id).unwrap();
    }
}

#[test]
fn background_permissions_preserve_each_requesting_client_including_cached_grants() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let owner = ClientId::new(1);
    let other = ClientId::new(2);
    let mut context = test.context(
        1,
        1,
        r#"
(yinz-declare-pane)
(define clients '())
(define (update event)
  (when (and (hash? event) (hash-contains? event "PermissionRequestResult"))
    (set! clients (append clients (list (hash-ref (yinz-command "GetPluginIds") "client_id"))))) #t)
(define (render rows cols) (string-append "size " (string-join (map number->string clients) ",") ";"))
"#,
    );
    context
        .plugin_config
        .initial_userspace_configuration
        .insert("shared", "true");
    test.load(context).unwrap();
    test.bridge.shared_plugin_ids.insert(id);
    test.connect(&[owner, other]);
    let instance = test.instance_id(id, owner);
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    for client in [other, other, owner] {
        test.bridge
            .request_permissions(
                id,
                instance,
                client,
                vec![PermissionType::RunCommands],
                shutdown.clone(),
            )
            .unwrap();
    }
    assert_eq!(test.bridge.permission_requests.len(), 1);
    let token = *test.bridge.permission_requests.keys().next().unwrap();
    // The default cache is isolated by the xtask test environment; this fixture has a unique URL.
    test.bridge
        .answer_permissions(token, PermissionStatus::Granted, None, shutdown.clone())
        .unwrap();
    test.settle(id);
    let rendered = frames(&mut test, id);
    assert!(
        rendered
            .iter()
            .any(|frame| frame == "size 1,2" || frame == "size 2,1"),
        "{rendered:?}"
    );
    test.receiver::<ScreenInstruction>()
        .try_iter()
        .for_each(drop);
    test.bridge
        .request_permissions(
            id,
            instance,
            other,
            vec![PermissionType::RunCommands],
            shutdown,
        )
        .unwrap();
    assert!(
        test.bridge.permission_requests.is_empty(),
        "grant should be cached"
    );
    test.settle(id);
    let rendered = frames(&mut test, id);
    assert!(
        rendered
            .iter()
            .any(|frame| frame == "size 1,2,2" || frame == "size 2,1,2"),
        "{rendered:?}"
    );
    test.bridge.unload_plugin(id).unwrap();
}

#[test]
fn attachment_generation_public_permission_result_preserves_requester() {
    use yinz_types::render_negotiation::AttachmentGeneration;
    for status in [PermissionStatus::Granted, PermissionStatus::Denied] {
        let mut test = TestBridge::new();
        let id = PluginId::new(1);
        let shared = ClientId::for_attachment(1, AttachmentGeneration([1; 16]));
        let old = ClientId::for_attachment(2, AttachmentGeneration([2; 16]));
        let new = ClientId::for_attachment(2, AttachmentGeneration([3; 16]));
        let owners = test.bridge.senders.session.clone();
        owners.register_attachment(shared);
        owners.register_attachment(old);
        let mut context = test.context(
            1,
            1,
            r#"
            (yinz-declare-pane)
            (define (update event)
              (when (hash-contains? event "PermissionRequestResult")
                (yinz-post-plugin "observed" "permission")) #f)
        "#,
        );
        context.client_id = shared;
        context
            .plugin_config
            .initial_userspace_configuration
            .insert("shared", "true");
        test.load(context).unwrap();
        test.bridge.shared_plugin_ids.insert(id);
        test.connect(&[shared, old]);
        let instance = test.instance_id(id, shared);
        let (shutdown, _) = tokio::sync::mpsc::channel(1);
        let gate = test.hold_executor(id);
        test.bridge
            .request_permissions(
                id,
                instance,
                old,
                vec![PermissionType::RunCommands],
                shutdown.clone(),
            )
            .unwrap();
        let token = *test.bridge.permission_requests.keys().next().unwrap();
        test.bridge
            .answer_permissions(token, status, None, shutdown.clone())
            .unwrap();
        owners.register_attachment(new);
        test.connect(&[shared, new]);
        gate.send(()).unwrap();
        test.settle(id);
        let observations = |test: &TestBridge| {
            test.receiver::<PluginInstruction>()
                .try_iter()
                .filter_map(|(msg, _)| match msg {
                    PluginInstruction::PluginReply(
                        _,
                        client,
                        _,
                        Event::CustomMessage(name, _),
                        _,
                    ) if name == "observed" => Some(client),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert!(observations(&test).is_empty());
        test.bridge
            .request_permissions(
                id,
                instance,
                new,
                vec![PermissionType::ReadFiles],
                shutdown.clone(),
            )
            .unwrap();
        let token = *test.bridge.permission_requests.keys().next().unwrap();
        test.bridge
            .answer_permissions(token, status, None, shutdown)
            .unwrap();
        test.settle(id);
        assert_eq!(observations(&test), [new]);
        test.bridge.unload_plugin(id).unwrap();
    }
}

#[test]
fn background_permission_cancellation_replays_in_order_and_rechecks_pending_requests() {
    for another_request in [false, true] {
        let mut test = TestBridge::new();
        let id = PluginId::new(1);
        let first = ClientId::new(1);
        let second = ClientId::new(2);
        test.connect(&[first, second]);
        let load_id = test.bridge.begin_plugin_load(id);
        for client in [1, 2] {
            let context = test.context(
                1,
                client,
                r#"
(yinz-declare-pane)
(define events '())
(define (update event)
  (when (and (hash? event) (hash-contains? event "CustomMessage"))
    (set! events (append events (list (list-ref (hash-ref event "CustomMessage") 1))))) #t)
(define (pipe message) (set! events (append events (list "pipe"))) #t)
(define (render rows cols) (string-append "size " (string-join events ",") ";"))
"#,
            );
            test.load(context).unwrap();
        }
        for (_, _, _, subscriptions) in test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .running_plugins_and_subscriptions()
        {
            subscriptions
                .lock()
                .unwrap()
                .insert(EventType::CustomMessage);
        }
        let probe = |client: ClientId| Event::CustomMessage("probe".into(), client.to_string());
        let (shutdown, _) = tokio::sync::mpsc::channel(1);
        let instance = test.instance_id(id, first);
        test.bridge
            .request_permissions(
                id,
                instance,
                first,
                vec![PermissionType::RunCommands],
                shutdown.clone(),
            )
            .unwrap();
        test.bridge
            .update_plugins(
                vec![(Some(id), Some(second), probe(first))],
                shutdown.clone(),
            )
            .unwrap();
        test.pipe(id, "cached-permission-pipe");
        test.bridge.remove_client(first);
        test.settle(id);
        let released = test.receiver::<PluginInstruction>().try_iter().any(|(event, _)| matches!(event, PluginInstruction::ReleasePluginInstancePipes(plugin, retired) if plugin == id && retired == instance));
        assert!(released);
        test.bridge.cancel_permission_requests(id, Some(instance));
        let replay = test
            .receiver::<PluginInstruction>()
            .try_iter()
            .find_map(|(event, _)| match event {
                PluginInstruction::ApplyCachedEvents {
                    load_id,
                    plugin_ids,
                    done_receiving_permissions,
                } => Some((load_id, plugin_ids, done_receiving_permissions)),
                _ => None,
            })
            .expect("cancelling the last recipient schedules replay");
        assert_eq!(replay.0, load_id);
        if another_request {
            let instance = test.instance_id(id, second);
            test.bridge
                .request_permissions(
                    id,
                    instance,
                    second,
                    vec![PermissionType::ReadFiles],
                    shutdown.clone(),
                )
                .unwrap();
        }
        test.bridge
            .apply_cached_events_for_load(replay.0, replay.1, replay.2, shutdown.clone())
            .unwrap();
        if another_request {
            assert_eq!(test.bridge.cached_events_for_pending_plugins[&id].len(), 2);
            let token = *test.bridge.permission_requests.keys().next().unwrap();
            test.bridge
                .answer_permissions(token, PermissionStatus::Denied, None, shutdown.clone())
                .unwrap();
        }
        test.bridge
            .update_plugins(vec![(Some(id), Some(second), probe(second))], shutdown)
            .unwrap();
        test.settle(id);
        assert!(frames(&mut test, id)
            .iter()
            .any(|frame| frame == "size 1,pipe,2"));
        assert_eq!(test.pipe_acknowledgements(), vec!["cached-permission-pipe"]);
        assert!(!test
            .bridge
            .cached_events_for_pending_plugins
            .contains_key(&id));
        test.bridge.unload_plugin(id).unwrap();
    }
}

#[test]
fn background_permission_callback_and_render_failures_retire_exact_instances() {
    use yinz_types::cli::{PluginOperation, PluginState};
    for render_failure in [false, true] {
        let mut test = TestBridge::new();
        let id = PluginId::new(1);
        let client = ClientId::new(1);
        let source = if render_failure {
            "(yinz-declare-pane) (define answered #f) (define (update event) (set! answered #t) #t) (define (render rows cols) (when answered (error \"permission render failed\")) \"\")"
        } else {
            "(define (update event) (error \"permission callback failed\"))"
        };
        let context = test.context(1, 1, source);
        test.load(context).unwrap();
        let context = test.context(1, 2, "(void)");
        test.load(context).unwrap();
        let runtime = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(id, Some(client))
            .unwrap();
        let generation = runtime.lock().unwrap().generation();
        let instance = test.instance_id(id, client);
        let (shutdown, _) = tokio::sync::mpsc::channel(1);
        test.bridge
            .request_permissions(
                id,
                instance,
                client,
                vec![PermissionType::RunCommands],
                shutdown.clone(),
            )
            .unwrap();
        let token = *test.bridge.permission_requests.keys().next().unwrap();
        test.receiver::<ScreenInstruction>()
            .try_iter()
            .for_each(drop);
        test.bridge
            .answer_permissions(token, PermissionStatus::Denied, None, shutdown)
            .unwrap();
        test.settle(id);
        assert!(!test
            .receiver::<ScreenInstruction>()
            .try_iter()
            .any(|(event, _)| matches!(event, ScreenInstruction::PluginBytes(_))));
        let failure = test
            .receiver::<PluginInstruction>()
            .try_iter()
            .find_map(|(event, _)| match event {
                PluginInstruction::PluginFailed {
                    plugin_id,
                    generation,
                    instance_id,
                    error,
                    failed_to_load,
                    load_id,
                    ..
                } => Some((
                    plugin_id,
                    generation,
                    instance_id,
                    error,
                    failed_to_load,
                    load_id,
                )),
                _ => None,
            })
            .expect("permission failures must reach host cleanup");
        assert_eq!(
            (failure.0, failure.1, failure.2),
            (id, generation, Some(instance))
        );
        assert!(failure.3.contains(if render_failure {
            "permission render failed"
        } else {
            "permission callback failed"
        }));
        test.bridge
            .plugin_failed(
                failure.0, failure.5, failure.1, failure.2, failure.3, failure.4,
            )
            .unwrap();
        test.settle(id);
        assert!(runtime.lock().unwrap().is_disposed());
        assert!(!test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(id, Some(ClientId::new(2)))
            .unwrap()
            .lock()
            .unwrap()
            .is_unavailable());
        let run = test.bridge.run_plugin_of_plugin_id(id).unwrap();
        let status = test
            .bridge
            .plugin_request(lifecycle_request(PluginOperation::Inspect, &run), client)
            .unwrap()
            .plugins
            .remove(0);
        assert_eq!(status.state, PluginState::Failed);
        assert!(status.latest_error.unwrap().contains("permission"));
        test.bridge.unload_plugin(id).unwrap();
    }
}

#[test]
fn background_reload_tracks_repointed_source_per_plugin() {
    use yinz_types::cli::PluginOperation as Op;
    for by_id in [false, true] {
        let mut test = TestBridge::new();
        let a = background_peer(&test, "a");
        let b = background_peer(&test, "b");
        for (path, name, grants) in [(&a, "a", r#"permissions "RunCommands""#), (&b, "b", "")] {
            std::fs::write(path,format!("runner \"exec\"\ncommand \"./peer\" \"declared\" \"size {name};\"\npane\n{grants}\n")).unwrap();
        }
        let alias = test._dirs[0].path().join("link");
        let link = alias.join("plugin.kdl");
        std::os::unix::fs::symlink(a.parent().unwrap(), &alias).unwrap();
        let run = RunPlugin {
            location: RunPluginLocation::File(link.clone()),
            ..Default::default()
        };
        let client = ClientId::new(1);
        let id = test
            .bridge
            .plugin_request(lifecycle_request(Op::Start, &run), client)
            .unwrap()
            .plugins[0]
            .id;
        test.finish_reload(id);
        let mut sibling = run.clone();
        sibling.configuration.insert("setting", "sibling");
        let mut start = lifecycle_request(Op::Start, &sibling);
        start.configuration = Some(sibling.configuration.clone().into_inner());
        let sibling_id = test.bridge.plugin_request(start, client).unwrap().plugins[0].id;
        test.finish_reload(sibling_id);
        let (shutdown, _) = tokio::sync::mpsc::channel(1);
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(b.parent().unwrap(), &alias).unwrap();
        let mut reload = lifecycle_request(
            Op::Reload,
            &RunPlugin {
                location: RunPluginLocation::File(a.clone()),
                ..Default::default()
            },
        );
        reload.configuration = Some(BTreeMap::new());
        if by_id {
            reload.target = Some(format!("plugin_{id}"));
        }
        assert_eq!(
            test.bridge.plugin_request(reload, client).unwrap().plugins[0].id,
            id
        );
        test.finish_reload(id);
        for (plugin, expected) in [(id, "size b"), (sibling_id, "size a")] {
            test.bridge
                .resize_plugin(plugin, 40, 5, shutdown.clone())
                .unwrap();
            test.settle(plugin);
            assert!(frames(&mut test, plugin)
                .iter()
                .any(|frame| frame == expected));
        }
        let statuses = test
            .bridge
            .plugin_request(lifecycle_request(Op::List, &run), client)
            .unwrap()
            .plugins;
        for (plugin, source) in [(id, &b), (sibling_id, &a)] {
            assert_eq!(
                statuses
                    .iter()
                    .find(|status| status.id == plugin)
                    .unwrap()
                    .location,
                Url::from_file_path(source.canonicalize().unwrap())
                    .unwrap()
                    .to_string()
            );
            let runtime = test
                .bridge
                .plugin_map
                .lock()
                .unwrap()
                .get_running_plugin(plugin, Some(client))
                .unwrap();
            assert_eq!(
                runtime
                    .lock()
                    .unwrap()
                    .env()
                    .permissions
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .contains(&PermissionType::RunCommands),
                plugin == sibling_id
            );
        }
        assert_eq!(
            test.bridge
                .get_plugin_ids_for_url(Url::from_file_path(&a).unwrap().as_str())
                .unwrap(),
            vec![sibling_id]
        );
        let resolved = RunPlugin {
            location: RunPluginLocation::File(b),
            ..Default::default()
        };
        assert_eq!(
            test.bridge
                .plugin_request(lifecycle_request(Op::Inspect, &resolved), client)
                .unwrap()
                .plugins[0]
                .id,
            id
        );
        test.bridge
            .plugin_request(lifecycle_request(Op::Stop, &resolved), client)
            .unwrap();
        test.bridge.unload_plugin(sibling_id).unwrap();
    }
}

#[test]
fn steel_prompt_cache_tracks_repointed_source_per_plugin() {
    use yinz_types::cli::PluginOperation as Op;
    for by_id in [false, true] {
        let mut test = TestBridge::new();
        let a = test._dirs[0].path().join("a.scm");
        let b = test._dirs[0].path().join("b.scm");
        for (path, name) in [(&a, "a"), (&b, "b")] {
            std::fs::write(
                path,
                format!(r#"(yinz-declare-pane) (define (render rows cols) "size {name};")"#),
            )
            .unwrap();
        }
        let link = test._dirs[0].path().join("link.scm");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        let run = RunPlugin {
            location: RunPluginLocation::File(link.clone()),
            ..Default::default()
        };
        let client = ClientId::new(1);
        let id = test
            .bridge
            .plugin_request(lifecycle_request(Op::Start, &run), client)
            .unwrap()
            .plugins[0]
            .id;
        test.finish_reload(id);
        let mut sibling = run.clone();
        sibling.configuration.insert("setting", "sibling");
        let mut start = lifecycle_request(Op::Start, &sibling);
        start.configuration = Some(sibling.configuration.clone().into_inner());
        let sibling_id = test.bridge.plugin_request(start, client).unwrap().plugins[0].id;
        test.finish_reload(sibling_id);
        let (shutdown, _) = tokio::sync::mpsc::channel(1);
        test.bridge
            .request_permissions(
                id,
                test.instance_id(id, client),
                client,
                vec![PermissionType::RunCommands],
                shutdown.clone(),
            )
            .unwrap();
        let token = *test.bridge.permission_requests.keys().next().unwrap();
        let cache_path = test._dirs[0].path().join("permissions.kdl");
        test.bridge
            .answer_permissions(
                token,
                PermissionStatus::Granted,
                Some(cache_path.clone()),
                shutdown.clone(),
            )
            .unwrap();
        test.settle(id);
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&b, &link).unwrap();
        let mut reload = lifecycle_request(Op::Reload, &run);
        reload.configuration = Some(BTreeMap::new());
        if by_id {
            reload.target = Some(format!("plugin_{id}"));
        }
        assert_eq!(
            test.bridge.plugin_request(reload, client).unwrap().plugins[0].id,
            id
        );
        test.finish_reload(id);
        for (plugin, expected) in [(id, "size b"), (sibling_id, "size a")] {
            test.bridge
                .resize_plugin(plugin, 40, 5, shutdown.clone())
                .unwrap();
            test.settle(plugin);
            assert!(frames(&mut test, plugin)
                .iter()
                .any(|frame| frame == expected));
        }
        let statuses = test
            .bridge
            .plugin_request(lifecycle_request(Op::List, &run), client)
            .unwrap()
            .plugins;
        for (plugin, source) in [(id, &b), (sibling_id, &a)] {
            assert_eq!(
                statuses
                    .iter()
                    .find(|status| status.id == plugin)
                    .unwrap()
                    .location,
                Url::from_file_path(source.canonicalize().unwrap())
                    .unwrap()
                    .to_string()
            );
            test.bridge
                .request_permissions(
                    plugin,
                    test.instance_id(plugin, client),
                    client,
                    vec![PermissionType::RunCommands],
                    shutdown.clone(),
                )
                .unwrap();
        }
        let prompts: Vec<_> = test
            .receiver::<ScreenInstruction>()
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ScreenInstruction::RequestPluginPermissions(plugin, permission) => {
                    Some((plugin, permission.name))
                },
                _ => None,
            })
            .collect();
        let b_key = b.canonicalize().unwrap().to_string_lossy().into_owned();
        assert!(prompts.contains(&(id, b_key.clone())));
        assert!(prompts.contains(&(
            sibling_id,
            a.canonicalize().unwrap().to_string_lossy().into_owned()
        )));
        let cache = PermissionCache::from_path(cache_path);
        assert!(cache.check_permissions(
            a.canonicalize().unwrap().to_string_lossy().into_owned(),
            &vec![PermissionType::RunCommands]
        ));
        assert!(!cache.check_permissions(b_key, &vec![PermissionType::RunCommands]));
        assert_eq!(
            test.bridge
                .get_plugin_ids_for_url(Url::from_file_path(&a).unwrap().as_str())
                .unwrap(),
            vec![sibling_id]
        );
        test.bridge
            .grant_permissions_to_location(
                Url::from_file_path(&a).unwrap().as_str(),
                vec![PermissionType::RunCommands],
                shutdown.clone(),
            )
            .unwrap();
        let runtime = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(id, Some(client))
            .unwrap();
        assert!(!runtime
            .lock()
            .unwrap()
            .env()
            .permissions
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|permissions| permissions.contains(&PermissionType::RunCommands)));
        let resolved = RunPlugin {
            location: RunPluginLocation::File(b),
            ..Default::default()
        };
        assert_eq!(
            test.bridge
                .plugin_request(lifecycle_request(Op::Inspect, &resolved), client)
                .unwrap()
                .plugins[0]
                .id,
            id
        );
        test.bridge
            .plugin_request(lifecycle_request(Op::Stop, &resolved), client)
            .unwrap();
        test.bridge.unload_plugin(sibling_id).unwrap();
    }
}

#[test]
fn background_reconciliation_isolates_rejections_and_retries_corrected_alias() {
    use yinz_types::cli::PluginOperation as Op;
    use yinz_types::input::layout::PluginAlias;
    let mut test = TestBridge::new();
    let source =
        yinz_test_support::stage_sdk_peer(test._dirs[0].path(), "idle", "").join("plugin.kdl");
    let valid = RunPlugin {
        location: RunPluginLocation::File(source),
        ..Default::default()
    };
    let rejected = RunPlugin {
        location: RunPluginLocation::Yinz(PluginTag::new("unknown-builtin")),
        ..Default::default()
    };
    let alias = RunPluginOrAlias::Alias(PluginAlias::new("correctable", &None, None));
    test.bridge
        .plugin_aliases
        .lock()
        .unwrap()
        .aliases
        .insert("correctable".into(), rejected.clone());
    let declarations = std::collections::BTreeSet::from([
        RunPluginOrAlias::Alias(PluginAlias::new("unknown-alias", &None, None)),
        alias,
        RunPluginOrAlias::RunPlugin(valid.clone()),
    ]);
    let client = ClientId::new(1);
    test.bridge
        .reconcile_background_plugins(declarations.clone(), client)
        .unwrap();
    test.finish_reload(PluginId::new(0));
    assert_eq!(
        test.bridge
            .configured_plugins
            .iter()
            .map(|entry| &entry.run)
            .collect::<Vec<_>>(),
        vec![&valid]
    );
    assert!(test
        .bridge
        .plugin_request(lifecycle_request(Op::Start, &rejected), client)
        .is_err());
    let mut corrected = valid.clone();
    corrected.configuration.insert("setting", "corrected");
    test.bridge
        .plugin_aliases
        .lock()
        .unwrap()
        .aliases
        .insert("correctable".into(), corrected);
    test.bridge
        .reconcile_background_plugins(declarations, client)
        .unwrap();
    test.finish_reload(PluginId::new(1));
    assert_eq!(test.bridge.configured_plugins.len(), 2);
    assert_eq!(
        test.bridge
            .plugin_request(lifecycle_request(Op::List, &valid), client)
            .unwrap()
            .plugins
            .len(),
        2
    );
    for id in [PluginId::new(0), PluginId::new(1)] {
        test.bridge.unload_plugin(id).unwrap();
    }
}

#[test]
fn picker_cwd_tracks_each_instance_without_locking_the_guest() {
    let mut test = TestBridge::new();
    let id = PluginId::new(99);
    let first = ClientId::new(1);
    let second = ClientId::new(2);
    let missing = ClientId::new(3);
    let original = tempdir().unwrap();
    let other = tempdir().unwrap();
    let moved = tempdir().unwrap();
    for (client, cwd) in [(1, original.path()), (2, other.path())] {
        let mut context = test.peer_context(99, client, "idle");
        context.plugin_cwd = cwd.to_owned();
        test.load(context).unwrap();
    }
    let plugin = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(first))
        .unwrap();
    {
        let _guest = plugin.lock().unwrap();
        assert_eq!(
            test.bridge
                .pick_cwd(Some(id), first, PathBuf::new())
                .unwrap(),
            original.path()
        );
        assert_eq!(
            test.bridge
                .pick_cwd(Some(id), second, PathBuf::new())
                .unwrap(),
            other.path()
        );
        assert!(test
            .bridge
            .pick_cwd(Some(id), missing, PathBuf::new())
            .is_err());
        assert_eq!(
            test.bridge
                .pick_cwd(None, missing, moved.path().to_owned())
                .unwrap(),
            moved.path()
        );
    }
    test.bridge
        .change_plugin_host_dir(moved.path().to_owned(), id, second, None)
        .unwrap();
    test.settle(id);
    assert_eq!(
        test.bridge
            .pick_cwd(Some(id), second, PathBuf::new())
            .unwrap(),
        moved.path()
    );
    assert_eq!(
        test.bridge
            .pick_cwd(Some(id), first, PathBuf::new())
            .unwrap(),
        original.path()
    );
    test.bridge
        .change_plugin_host_dir(moved.path().join("absent"), id, second, None)
        .unwrap();
    test.settle(id);
    assert_eq!(
        test.bridge
            .pick_cwd(Some(id), second, PathBuf::new())
            .unwrap(),
        moved.path()
    );
    test.bridge
        .plugin_map
        .lock()
        .unwrap()
        .remove_instance(id, first);
    assert!(test
        .bridge
        .pick_cwd(Some(id), first, PathBuf::new())
        .is_err());
    test.bridge.shared_plugin_ids.insert(id);
    assert_eq!(
        test.bridge
            .pick_cwd(Some(id), first, PathBuf::new())
            .unwrap(),
        moved.path()
    );
    {
        let mut map = test.bridge.plugin_map.lock().unwrap();
        assert!(map.rekey_client(id, second, missing));
        assert!(map.instance_cwd(id, Some(second)).is_none());
        assert_eq!(map.instance_cwd(id, Some(missing)).unwrap(), moved.path());
    }
    test.bridge
        .change_plugin_host_dir(original.path().to_owned(), id, missing, None)
        .unwrap();
    test.settle(id);
    assert_eq!(
        test.bridge
            .pick_cwd(Some(id), first, PathBuf::new())
            .unwrap(),
        original.path()
    );
    test.bridge.unload_plugin(id).unwrap();
    assert!(test
        .bridge
        .pick_cwd(Some(id), missing, PathBuf::new())
        .is_err());
    test.settle(id);
    assert!(test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .instance_cwd(id, None)
        .is_none());
}

#[test]
fn picker_ownership_busy_clients_and_startup_cancellation() {
    use yinz_types::internal_ids::TerminalId;
    use yinz_types::pick::{PickCommand as Pick, PickKind, PickOptions};
    let mut test = TestBridge::new();
    let first = ClientId::new(1);
    let second = ClientId::new(2);
    test.connect(&[first, second]);
    let caller = PluginId::new(99);
    let context = test.peer_context(99, 1, "idle");
    test.load(context).unwrap();
    let caller_instance = test.instance_id(caller, first);
    let finder_instance = PluginInstanceId::default();
    let start = |id: &str| Pick::Start {
        request_id: id.into(),
        options: PickOptions {
            kind: PickKind::File,
            roots: Some(vec!["/tmp".into()]),
            extensions: Some(vec!["pdf".into()]),
            hidden: None,
            timeout_ms: None,
        },
    };
    let finder = PluginId::new(0);
    test.bridge.plugin_executor.register_plugin(finder);
    let release = test.hold_executor(finder);
    test.bridge
        .pick_command(
            caller,
            caller_instance,
            Some(1),
            first,
            PathBuf::from("/tmp"),
            start("one"),
        )
        .unwrap();
    assert!(!test.bridge.panes.lock().unwrap().background(finder));
    // Also retain coverage of the legacy terminal attachment protocol.
    test.bridge.picks.get_mut(&finder).unwrap().pane = None;
    assert!(test
        .bridge
        .pick_command(
            caller,
            caller_instance,
            Some(1),
            first,
            PathBuf::from("/tmp"),
            start("busy")
        )
        .unwrap_err()
        .contains("busy"));
    let request = test
        .bridge
        .pick_command(
            finder,
            finder_instance,
            None,
            first,
            PathBuf::new(),
            Pick::Request,
        )
        .unwrap()
        .unwrap();
    assert_eq!(request.options.extensions, Some(vec!["pdf".into()]));
    assert!(test
        .bridge
        .pick_command(
            finder,
            PluginInstanceId::default(),
            None,
            first,
            PathBuf::new(),
            Pick::Complete {
                result: Ok(Some("/tmp/wrong".into()))
            }
        )
        .is_err());
    test.bridge
        .pick_command(
            finder,
            finder_instance,
            None,
            first,
            PathBuf::new(),
            Pick::Attach {
                pane_id: PaneId::Terminal(TerminalId::new(12)),
            },
        )
        .unwrap();
    test.receiver::<ScreenInstruction>()
        .try_iter()
        .for_each(drop);
    test.bridge
        .pick_command(
            caller,
            PluginInstanceId::default(),
            Some(2),
            first,
            PathBuf::new(),
            Pick::Cancel {
                request_id: "one".into(),
                timeout: false,
            },
        )
        .unwrap();
    assert_eq!(test.receiver::<ScreenInstruction>().try_iter().count(), 0);
    test.bridge
        .pick_command(
            finder,
            finder_instance,
            None,
            first,
            PathBuf::new(),
            Pick::Complete {
                result: Ok(Some("/tmp/a.pdf".into())),
            },
        )
        .unwrap();
    assert!(
        matches!(test.receiver::<ScreenInstruction>().recv_timeout(rv::default_timeout()).unwrap().0, ScreenInstruction::RetirePicker { finder: id, pane: Some(_), client } if id == finder && client == first)
    );
    assert!(test
        .bridge
        .pick_command(
            caller,
            caller_instance,
            Some(1),
            first,
            PathBuf::new(),
            start("still busy")
        )
        .is_err());
    test.bridge
        .pick_command(
            finder,
            finder_instance,
            None,
            first,
            PathBuf::new(),
            Pick::Complete { result: Ok(None) },
        )
        .unwrap();
    assert_eq!(test.receiver::<ScreenInstruction>().try_iter().count(), 0);
    let other = PluginId::new(1);
    test.bridge.plugin_executor.register_plugin(other);
    let release_other = test.hold_executor(other);
    test.bridge
        .pick_command(
            caller,
            caller_instance,
            Some(1),
            second,
            PathBuf::from("/tmp"),
            start("two"),
        )
        .unwrap();
    assert_eq!(test.bridge.picks.len(), 2);
    test.bridge.picks.get_mut(&other).unwrap().pane = None;
    test.bridge.picks[&other]
        .opening
        .store(true, Ordering::SeqCst);
    test.bridge
        .pick_command(
            caller,
            caller_instance,
            Some(1),
            second,
            PathBuf::new(),
            Pick::Cancel {
                request_id: "two".into(),
                timeout: true,
            },
        )
        .unwrap();
    assert!(test
        .bridge
        .pick_command(
            other,
            PluginInstanceId::default(),
            None,
            second,
            PathBuf::new(),
            Pick::Request
        )
        .is_err());
    test.bridge.pick_retired(finder);
    assert_eq!(test.bridge.picks.len(), 1);
    test.bridge.unload_plugin(finder).unwrap();
    test.receiver::<ScreenInstruction>()
        .try_iter()
        .for_each(drop);
    test.bridge.unload_plugin(other).unwrap();
    assert!(!test.receiver::<ScreenInstruction>().try_iter().any(|(instruction, _)| matches!(instruction, ScreenInstruction::RetirePicker { finder, .. } if finder == other)));
    test.bridge
        .pick_command(
            other,
            PluginInstanceId::default(),
            None,
            second,
            PathBuf::new(),
            Pick::Attach {
                pane_id: PaneId::Terminal(TerminalId::new(16)),
            },
        )
        .unwrap();
    assert!(test.receiver::<ScreenInstruction>().try_iter().any(|(instruction, _)| matches!(instruction, ScreenInstruction::RetirePicker { finder, pane: Some(_), .. } if finder == other)));
    release.send(()).unwrap();
    release_other.send(()).unwrap();
    test.bridge.pick_retired(other);
    assert!(test.bridge.picks.is_empty());
    assert!(test
        .bridge
        .pick_command(
            caller,
            caller_instance,
            None,
            ClientId::new(3),
            PathBuf::new(),
            start("disconnected")
        )
        .is_err());
}

#[test]
fn picker_lifecycle_retires_owned_panes_before_replying_to_surviving_callers() {
    use yinz_types::internal_ids::TerminalId;
    use yinz_types::pick::{PickCommand as Pick, PickKind, PickOptions};
    for (cause, stage) in [
        ("caller unload", "plugin"),
        ("caller reload", "plugin"),
        ("finder reload", "plugin"),
        ("shared disconnect", "plugin"),
        ("caller unload", "attached"),
        ("caller reload", "attached"),
        ("finder reload", "attached"),
        ("disconnect", "attached"),
        ("shared disconnect", "attached"),
        ("shared disconnect last client", "attached"),
        ("shared disconnect", "loading"),
        ("shared disconnect", "opening"),
        ("shared disconnect", "failed open"),
    ] {
        let mut test = TestBridge::new();
        let client = ClientId::new(1);
        test.connect(&[client]);
        let caller = PluginId::new(99);
        let mut context = test.peer_context(99, 1, "idle");
        let shared = cause.starts_with("shared");
        if shared {
            context
                .plugin_config
                .initial_userspace_configuration
                .insert("shared", "true");
            test.bridge.shared_plugin_ids.insert(caller);
            if cause == "shared disconnect" {
                test.connect(&[client, ClientId::new(2)]);
            }
        }
        test.load(context).unwrap();
        let caller_instance = test.instance_id(caller, client);
        let finder = PluginId::new(0);
        test.bridge.plugin_executor.register_plugin(finder);
        let release = test.hold_executor(finder);
        test.bridge
            .pick_command(
                caller,
                caller_instance,
                Some(1),
                client,
                PathBuf::from("/tmp"),
                Pick::Start {
                    request_id: cause.into(),
                    options: PickOptions {
                        kind: PickKind::File,
                        roots: None,
                        extensions: None,
                        hidden: None,
                        timeout_ms: None,
                    },
                },
            )
            .unwrap();
        let finder_instance = PluginInstanceId::default();
        if stage != "plugin" {
            // Exercise cancellation races for legacy drivers that open a separate terminal.
            test.bridge.picks.get_mut(&finder).unwrap().pane = None;
        }
        if stage == "attached" {
            test.bridge
                .pick_command(
                    finder,
                    finder_instance,
                    None,
                    client,
                    PathBuf::new(),
                    Pick::Attach {
                        pane_id: PaneId::Terminal(TerminalId::new(12)),
                    },
                )
                .unwrap();
        } else if stage != "loading" && stage != "plugin" {
            test.bridge.picks[&finder]
                .opening
                .store(true, Ordering::SeqCst);
        }
        test.receiver::<ScreenInstruction>()
            .try_iter()
            .for_each(drop);
        test.receiver::<PluginInstruction>()
            .try_iter()
            .for_each(drop);
        match cause {
            "caller unload" => test.bridge.unload_plugin(caller).unwrap(),
            "caller reload" => test.bridge.reload_plugin_with_id(caller).unwrap(),
            "finder reload" => test.bridge.reload_plugin_with_id(finder).unwrap(),
            "disconnect" | "shared disconnect" | "shared disconnect last client" => {
                test.bridge.remove_client(client);
                test.settle(caller);
            },
            _ => unreachable!(),
        }
        assert!(test.bridge.picks[&finder].cancelled.load(Ordering::SeqCst));
        if stage == "opening" || stage == "failed open" {
            assert!(!test.receiver::<ScreenInstruction>().try_iter().any(
                |(instruction, _)| matches!(instruction, ScreenInstruction::RetirePicker { .. })
            ));
            assert!(!test.receiver::<PluginInstruction>().try_iter().any(
                |(instruction, _)| matches!(
                    instruction,
                    PluginInstruction::PluginEvent(_, _, _, Event::PickResult(_))
                )
            ));
            test.bridge
                .pick_command(
                    finder,
                    finder_instance,
                    None,
                    client,
                    PathBuf::new(),
                    if stage == "opening" {
                        Pick::Attach {
                            pane_id: PaneId::Terminal(TerminalId::new(12)),
                        }
                    } else {
                        Pick::Complete {
                            result: Err("failed to open picker terminal".into()),
                        }
                    },
                )
                .unwrap();
        }
        let retirements: Vec<_> = test
            .receiver::<ScreenInstruction>()
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ScreenInstruction::RetirePicker {
                    finder: id,
                    pane,
                    client: owner,
                } => {
                    assert_eq!(id, finder);
                    assert_eq!(owner, client);
                    Some(pane)
                },
                _ => None,
            })
            .collect();
        assert_eq!(
            retirements,
            vec![if stage == "attached" || stage == "opening" {
                Some(PaneId::Terminal(TerminalId::new(12)))
            } else if stage == "plugin" {
                Some(PaneId::Plugin(finder))
            } else {
                None
            }],
            "{cause} {stage}"
        );
        assert!(
            !test
                .receiver::<PluginInstruction>()
                .try_iter()
                .any(|(instruction, _)| matches!(
                    instruction,
                    PluginInstruction::PluginEvent(_, _, _, Event::PickResult(_))
                )),
            "{cause}"
        );
        if cause == "shared disconnect" {
            assert_eq!(test.instance_id(caller, ClientId::new(2)), caller_instance);
        }
        test.bridge.pick_retired(finder);
        test.bridge.pick_retired(finder);
        let replies: Vec<_> = test
            .receiver::<PluginInstruction>()
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PluginInstruction::PluginEvent(id, owner, 1, Event::PickResult(result))
                    if id == caller && owner == client =>
                {
                    Some(result)
                },
                _ => None,
            })
            .collect();
        assert_eq!(
            replies.len(),
            usize::from(cause == "finder reload" || shared),
            "{cause}"
        );
        if let Some(reply) = replies.first() {
            assert_eq!(reply.request_id, cause);
            assert!(reply.result.is_err());
            if shared {
                assert_eq!(reply.result, Err("picker client disconnected".into()));
            }
        }
        assert!(test.bridge.picks.is_empty());
        let driver_closures = test.receiver::<ScreenInstruction>().try_iter().filter(|(instruction, _)|
            matches!(instruction, ScreenInstruction::ClosePane(PaneId::Plugin(id), ..) if *id == finder)).count();
        assert_eq!(
            driver_closures,
            usize::from(stage != "plugin"),
            "{cause} {stage}"
        );
        let loading_cancel = test.bridge.cancel_token(finder);
        test.bridge.unload_plugin(finder).unwrap();
        assert!(loading_cancel.load(Ordering::Acquire));
        assert!(!test
            .bridge
            .loading_plugins
            .iter()
            .any(|(id, _)| *id == finder));
        assert!(!test.bridge.panes.lock().unwrap().contains(finder));
        release.send(()).unwrap();
    }
}

#[test]
fn idle_cli_subscribers_get_snapshots_after_reconnect_and_peer_removal() {
    let mut test = TestBridge::new();
    let first = ClientId::new(7);
    let second = ClientId::new(8);
    for _ in 0..20 {
        for client in [first, second] {
            test.bridge
                .subscribe_cli_client_to_events(client, vec!["PaneUpdate".into()]);
            assert!(
                test.receiver::<ScreenInstruction>()
                    .try_iter()
                    .any(|(instruction, _)| matches!(
                        instruction,
                        ScreenInstruction::SetCliEventSubscribersPresent(true)
                    )),
                "each idle subscription requests its own snapshot"
            );
        }
        test.bridge.remove_client(first);
        assert!(!test
            .receiver::<ScreenInstruction>()
            .try_iter()
            .any(|(instruction, _)| matches!(
                instruction,
                ScreenInstruction::SetCliEventSubscribersPresent(false)
            )));
        test.bridge.forward_events_to_cli_subscribers(&[(
            None,
            None,
            Event::PaneUpdate(Default::default()),
        )]);
        let recipients: Vec<_> = test
            .receiver::<ServerInstruction>()
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ServerInstruction::EventUpdateToClient(client, _, _) => Some(client),
                _ => None,
            })
            .collect();
        assert_eq!(recipients, [second]);
        test.bridge.remove_client(second);
        assert!(test
            .receiver::<ScreenInstruction>()
            .try_iter()
            .any(|(instruction, _)| matches!(
                instruction,
                ScreenInstruction::SetCliEventSubscribersPresent(false)
            )));
    }
}

#[test]
fn shared_cell_pixel_size_events_keep_the_reporting_client_and_need_no_permission() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let owner = ClientId::new(1);
    let actor = ClientId::new(2);
    let mut context = test.peer_context(1, 1, "events");
    context
        .plugin_config
        .initial_userspace_configuration
        .insert("shared", "true");
    test.load(context).unwrap();
    test.bridge.shared_plugin_ids.insert(id);
    test.connect(&[owner, actor]);
    let event = Event::CellPixelSizeChanged(Some(yinz_types::pane_size::SizeInPixels {
        width: 11,
        height: 22,
    }));
    {
        let map = test.bridge.plugin_map.lock().unwrap();
        let plugin = map.get_running_plugin(id, Some(owner)).unwrap();
        let plugin = plugin.lock().unwrap();
        plugin
            .env()
            .subscriptions
            .lock()
            .unwrap()
            .insert(EventType::CellPixelSizeChanged);
        assert_eq!(
            check_event_permission(plugin.env(), &event),
            (PermissionStatus::Granted, None)
        );
    }
    frames(&mut test, id);
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge
        .update_plugins(vec![(None, Some(actor), event)], shutdown)
        .unwrap();
    test.settle(id);
    let rendered = frames(&mut test, id);
    assert!(!rendered.is_empty());
    assert!(
        rendered.iter().all(|frame| frame == "size 2:11"),
        "{rendered:?}"
    );
    // Reports that arrive during loading must keep the same client when replayed.
    test.bridge.cache_plugin_events(id);
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge
        .update_plugins(
            vec![(
                Some(id),
                Some(actor),
                Event::CellPixelSizeChanged(Some(yinz_types::pane_size::SizeInPixels {
                    width: 13,
                    height: 26,
                })),
            )],
            shutdown.clone(),
        )
        .unwrap();
    test.bridge
        .apply_cached_events(vec![id], true, shutdown)
        .unwrap();
    test.settle(id);
    let rendered = frames(&mut test, id);
    assert!(!rendered.is_empty());
    assert!(
        rendered.iter().all(|frame| frame == "size 2:13"),
        "{rendered:?}"
    );
    test.bridge.unload_plugin(id).unwrap();
}

/// Keybinds that bind `key` in normal mode, to tell one client's keybinds from another's.
fn keybinds_binding(key: char) -> Keybinds {
    let mut keybinds = Keybinds::default();
    keybinds.0.entry(InputMode::Normal).or_default().insert(
        yinz_types::keys::KeyWithModifier::new(yinz_types::keys::BareKey::Char(key)),
        vec![yinz_types::input::actions::Action::NoOp],
    );
    keybinds
}

/// Whether `instructions` hold an `InitialKeybinds` with `keybinds`, addressed to `plugin` and
/// `client`.
fn sent_initial_keybinds(
    instructions: &channels::Receiver<(PluginInstruction, yinz_types::diagnostics::ErrorContext)>,
    plugin: PluginId,
    client: ClientId,
    generation: u64,
) -> bool {
    instructions.try_iter().any(|(instruction, _)| {
        matches!(instruction, PluginInstruction::InitialKeybinds(p, c, g, _)
            if (p, c, g) == (plugin, client, generation))
    })
}

/// A session-wide reconfigure leaves no entry for `ClientId::NONE`. It moves the keybinds and base
/// mode that a plugin whose owner has left loads and subscribes with.
#[test]
fn a_reconfigure_without_a_client_moves_the_session_wide_keybinds() {
    let mut test = TestBridge::new();
    let departed = ClientId::new(1);
    test.bridge.add_client(departed).unwrap();
    test.bridge.remove_client(departed);
    let keybinds = keybinds_binding('g');

    test.bridge
        .reconfigure(
            ClientId::NONE,
            Some(keybinds.clone()),
            Some(InputMode::Locked),
            None,
            None,
            None,
        )
        .unwrap();

    assert!(!test.bridge.keybinds.contains_key(&ClientId::NONE));
    assert!(!test.bridge.base_modes.contains_key(&ClientId::NONE));
    let context = test.peer_context(1, departed.get(), "idle");
    assert_eq!(context.keybinds, keybinds);
    assert_eq!(context.default_mode, InputMode::Locked);
    let instructions = test.receiver::<PluginInstruction>();
    instructions.try_iter().for_each(drop);
    test.load(context).unwrap();
    let plugin = PluginId::new(1);
    let (generation, instance) = {
        let running = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(plugin, Some(departed))
            .unwrap();
        let running = running.lock().unwrap();
        assert_eq!(
            running.env().actor_settings(),
            (keybinds, InputMode::Locked)
        );
        (running.generation().unwrap(), running.instance_id)
    };
    test.bridge
        .send_initial_keybinds_to_plugin(plugin, departed, instance, true);
    assert!(sent_initial_keybinds(
        &instructions,
        plugin,
        departed,
        generation
    ));
}

/// An instance whose owner has no keybinds of its own (here a CLI connection's, in a session
/// nobody was attached to) runs with the session-wide ones, so a client's reconfigure moving those
/// reconfigures it too, and it hears the new keybinds under its own owner's id.
#[test]
fn orphaned_instances_follow_reconfigures_under_their_owner_id() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let cli = ClientId::new(7);
    let client = ClientId::new(2);
    let context = test.peer_context(1, cli.get(), "keys");
    test.load(context).unwrap();
    test.connect(&[client]);
    let instructions = test.receiver::<PluginInstruction>();
    instructions.try_iter().for_each(drop);
    let keybinds = keybinds_binding('g');

    test.bridge
        .reconfigure(
            client,
            Some(keybinds.clone()),
            Some(InputMode::Locked),
            None,
            None,
            None,
        )
        .unwrap();
    test.settle(plugin);

    let instance = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(plugin, Some(cli))
        .unwrap();
    assert_eq!(instance.lock().unwrap().env().keybinds, keybinds);
    assert_eq!(
        instance.lock().unwrap().env().default_mode,
        InputMode::Locked
    );
    assert!(sent_initial_keybinds(
        &instructions,
        plugin,
        cli,
        instance.lock().unwrap().generation().unwrap()
    ));
    test.bridge.unload_plugin(plugin).unwrap();
}

/// The session's first client gets no reconfigure of its own when it attaches. It keeps the
/// keybinds and base mode it attached with when another client's reconfigure moves the
/// session-wide ones.
#[test]
fn the_first_client_keeps_its_keybinds_when_another_reconfigures() {
    let mut test = TestBridge::new();
    let first = ClientId::new(1);
    let second = ClientId::new(2);
    test.bridge.add_client(first).unwrap();
    let keybinds = keybinds_binding('g');

    test.bridge
        .reconfigure(
            second,
            Some(keybinds.clone()),
            Some(InputMode::Locked),
            None,
            None,
            None,
        )
        .unwrap();

    let context = test.peer_context(1, first.get(), "idle");
    assert_eq!(context.keybinds, Keybinds::default());
    assert_eq!(context.default_mode, InputMode::Normal);
    let departed = test.peer_context(2, 9, "idle");
    assert_eq!(departed.keybinds, keybinds);
    assert_eq!(departed.default_mode, InputMode::Locked);
}

/// A shared plugin handed over to a remaining client runs with that client's keybinds and base
/// mode, not those of the client that left.
#[test]
fn a_rekeyed_shared_plugin_takes_its_new_owners_keybinds() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let departing = ClientId::new(1);
    let remaining = ClientId::new(2);
    test.connect(&[departing, remaining]);
    test.bridge
        .reconfigure(
            departing,
            Some(keybinds_binding('d')),
            Some(InputMode::Pane),
            None,
            None,
            None,
        )
        .unwrap();
    let keybinds = keybinds_binding('r');
    test.bridge
        .reconfigure(
            remaining,
            Some(keybinds.clone()),
            Some(InputMode::Locked),
            None,
            None,
            None,
        )
        .unwrap();
    let mut context = test.peer_context(1, departing.get(), "keys");
    context
        .plugin_config
        .initial_userspace_configuration
        .insert("shared", "true");
    test.load(context).unwrap();
    test.bridge.shared_plugin_ids.insert(plugin);
    let instructions = test.receiver::<PluginInstruction>();
    instructions.try_iter().for_each(drop);

    test.bridge.remove_client(departing);
    test.settle(plugin);

    let instance = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(plugin, Some(remaining))
        .unwrap();
    assert_eq!(instance.lock().unwrap().env().keybinds, keybinds);
    assert_eq!(
        instance.lock().unwrap().env().default_mode,
        InputMode::Locked
    );
    assert!(sent_initial_keybinds(
        &instructions,
        plugin,
        remaining,
        instance.lock().unwrap().generation().unwrap()
    ));
    assert!(!test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .client_configurations
        .lock()
        .unwrap()
        .contains_key(&departing));
    test.bridge.unload_plugin(plugin).unwrap();
}

/// A load handled after its client's `RemoveClient` gets a token of its own and registers
/// nothing: no `RemoveClient` will come back to forget it. Its instance is not cancelled.
#[test]
fn a_late_load_for_a_departed_client_registers_no_token() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let departed = ClientId::new(1);
    test.bridge.add_client(departed).unwrap();
    test.bridge.remove_client(departed);

    let context = test.peer_context(1, departed.get(), "idle");
    assert!(!context.client_cancel.load(Ordering::Acquire));
    test.load(context).unwrap();

    assert!(!test
        .bridge
        .client_cancellations
        .lock()
        .unwrap()
        .contains_key(&departed));
    assert!(test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .contains(plugin, departed));
    test.bridge.unload_plugin(plugin).unwrap();
}

/// With nobody attached, a CLI connection owns what it launches. Its work keeps running after
/// the CLI exits, whether the CLI's `RemoveClient` is handled before the load or after it.
#[test]
fn a_headless_cli_load_survives_the_cli_disconnecting() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let cli = ClientId::new(5);
    let context = test.peer_context(1, cli.get(), "idle");
    let token = context.client_cancel.clone();
    test.load(context).unwrap();

    test.bridge.remove_client(cli);
    test.settle(plugin);

    assert!(!token.load(Ordering::Acquire));
    assert!(test.bridge.plugin_map.lock().unwrap().contains(plugin, cli));
    test.bridge.unload_plugin(plugin).unwrap();
}

#[test]
fn a_plugin_opened_in_place_of_a_pane_refuses_an_existing_instance() {
    let mut test = TestBridge::new();
    let run = RunPlugin {
        location: RunPluginLocation::File(PathBuf::from("/hook.scm")),
        ..Default::default()
    };
    let id = PluginId::new(7);
    // Loading counts as existing: its pane is already on its way somewhere.
    test.bridge.loading_plugins.insert((id, run.clone()));
    let refused = crate::load_plugin_in_place_of(
        &mut test.bridge,
        &PluginAliases::default(),
        "file:/hook.scm",
        BTreeMap::new(),
        PathBuf::from("/"),
        yinz_types::internal_ids::TabId::new(0),
        ClientId::new(1),
        |_, _| shown(),
    )
    .unwrap_err();
    assert!(
        format!("{refused:#}").contains("already exists"),
        "{refused:#}"
    );
    assert_eq!(test.bridge.next_plugin_id, 0, "nothing was loaded");
    let unknown = crate::load_plugin_in_place_of(
        &mut test.bridge,
        &PluginAliases::default(),
        "no-such-alias",
        BTreeMap::new(),
        PathBuf::from("/"),
        yinz_types::internal_ids::TabId::new(0),
        ClientId::new(1),
        |_, _| shown(),
    )
    .unwrap_err();
    assert!(
        format!("{unknown:#}").contains("not a plugin or a known alias"),
        "{unknown:#}"
    );
    assert_eq!(test.bridge.next_plugin_id, 0);
    assert!(test.receiver::<ScreenInstruction>().is_empty());
    test.bridge.loading_plugins.clear();
}

#[test]
fn compact_tooltip_loading_container_ids_are_never_assigned_to_guests() {
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    test.bridge.next_plugin_id = yinz_bus::plugins::PLUGIN_ID_LIMIT;
    let error = test
        .bridge
        .load_plugin(
            &None,
            None,
            Size::default(),
            None,
            false,
            Some(client),
            shown(),
        )
        .unwrap_err();
    assert!(error.to_string().contains("plugin IDs exhausted"));
}

#[test]
fn a_load_that_cannot_be_prepared_still_uses_up_its_plugin_id() {
    use std::os::unix::fs::PermissionsExt;
    if nix::unistd::Uid::effective().is_root() {
        return; // Root writes into a read-only directory, so the load would not fail.
    }
    /// Gives the host its temporary root back, however the test ends.
    struct Writable(PathBuf);
    impl Drop for Writable {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    let path = test._dirs[0].path().join("plain.scm");
    std::fs::write(
        &path,
        "(yinz-declare-pane)\n(define (render rows cols) \"\")",
    )
    .unwrap();
    let run = Some(RunPlugin {
        location: RunPluginLocation::File(path),
        ..Default::default()
    });
    let load = |test: &mut TestBridge| {
        test.bridge.load_plugin(
            &run,
            None,
            Size::default(),
            None,
            false,
            Some(client),
            shown(),
        )
    };
    // A root the host cannot write has no room for the plugin's /data, so the load fails
    // before it is prepared.
    let root = Writable(test.bridge.temporary_root.path().to_owned());
    std::fs::set_permissions(&root.0, std::fs::Permissions::from_mode(0o500)).unwrap();
    assert!(load(&mut test).is_err());
    drop(root);
    // The failed load's id is not handed out again: the screen keeps unloaded ids to drop late
    // pane records for them.
    let (plugin_id, _) = load(&mut test).unwrap();
    assert_eq!(plugin_id, PluginId::new(1));
    test.settle(plugin_id);
}

#[test]
fn a_client_attaching_before_the_declaration_is_read_gets_the_declared_surface() {
    let mut test = TestBridge::new();
    let (first, second) = (ClientId::new(1), ClientId::new(2));
    test.connect(&[first]);
    let plugin_id = PluginId::new(1);
    test.bridge.cancel_token(plugin_id);
    test.bridge.plugin_executor.register_plugin(plugin_id);
    let path = yinz_test_support::stage_sdk_peer(test._dirs[0].path(), "ready", "pane");
    let config = test
        .bridge
        .select_plugin(&RunPlugin {
            location: RunPluginLocation::File(path),
            ..Default::default()
        })
        .unwrap();
    // The first load has not read the declaration yet, as a git plugin's has not while its
    // repository resolves; the plugin is known, so a client attaching now finds it.
    test.bridge
        .panes
        .lock()
        .unwrap()
        .request(plugin_id, 1, shown());
    let mut context = LoadingContext::new(
        &test.bridge,
        None,
        config,
        plugin_id,
        first,
        None,
        Size { rows: 5, cols: 20 },
    )
    .unwrap();
    context.plugin_own_cache_dir = test._dirs[0].path().join("cache-pending");
    test.bridge.add_client(second).unwrap();
    test.wait_for_executor(plugin_id);
    // The declaration is read, and the first load runs, for every connected client.
    drop(
        test.bridge
            .panes
            .lock()
            .unwrap()
            .declare(plugin_id, 1, true),
    );
    let done = yinz_test_support::Watched::new(None);
    let observed = done.clone();
    test.bridge.plugin_executor.execute_for_plugin_tagged(
        plugin_id,
        "first load",
        false,
        move |senders, plugin_map, connected_clients| {
            let result =
                PluginLoader::new(context, senders, plugin_map, connected_clients).start_plugin();
            *observed.lock() = Some(result.is_ok());
        },
    );
    let loaded = done.wait_until(
        "the first load",
        rv::remaining(Duration::from_secs(30)),
        |done| *done,
    );
    assert!(loaded, "the first load succeeds");
    let map = test.bridge.plugin_map.lock().unwrap();
    for client in [first, second] {
        let (plugin, _) = map
            .get_running_plugin_and_subscriptions(plugin_id, client)
            .unwrap_or_else(|| panic!("no instance for {client}"));
        assert_eq!(
            plugin.lock().unwrap().env().surface,
            Surface::Pane,
            "the instance of {client} follows the declaration"
        );
    }
}

/// Shared picks show Strider's declared plugin pane directly as an overlay.
#[test]
fn the_picker_driver_shows_strider_as_a_plugin_overlay() {
    use yinz_types::pick::{PickCommand as Pick, PickKind, PickOptions};
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    let caller = PluginId::new(99);
    let context = test.peer_context(99, 1, "idle");
    test.load(context).unwrap();
    let caller_instance = test.instance_id(caller, client);
    let screen = test.receiver::<ScreenInstruction>();
    screen.try_iter().for_each(drop);
    let finder = test.bridge.next_plugin_id();
    test.bridge.plugin_executor.register_plugin(finder);
    let release = test.hold_executor(finder);
    test.bridge
        .pick_command(
            caller,
            caller_instance,
            Some(1),
            client,
            PathBuf::from("/tmp"),
            Pick::Start {
                request_id: "one".into(),
                options: PickOptions {
                    kind: PickKind::File,
                    roots: Some(vec!["/tmp".into()]),
                    extensions: None,
                    hidden: None,
                    timeout_ms: None,
                },
            },
        )
        .unwrap();
    // The declaration is read before the load is queued, so this is all the screen hears.
    let sent: Vec<_> = screen
        .try_iter()
        .map(|(instruction, _)| instruction)
        .collect();
    assert!(
        sent.iter().any(
            |i| matches!(i, ScreenInstruction::AddPlugin(request) if request.plugin_id == finder)
        ),
        "{sent:?}"
    );
    let panes = test.bridge.panes.lock().unwrap();
    assert_eq!(panes.surface(finder), Some(Surface::Pane));
    assert!(!panes.background(finder));
    drop(panes);
    assert_eq!(
        test.bridge.picks[&finder].pane,
        Some(PaneId::Plugin(finder))
    );
    test.bridge
        .pick_command(
            caller,
            caller_instance,
            Some(1),
            client,
            PathBuf::new(),
            Pick::Cancel {
                request_id: "one".into(),
                timeout: false,
            },
        )
        .unwrap();
    release.send(()).unwrap();
    test.settle(finder);
}

/// A reload retires the old instance at once, but a handler that instance was still running can
/// subscribe afterwards. Its background registration must not reach the screen: after a reload
/// that declares a pane, it would put back the registry entry the screen dropped.
#[test]
fn a_retired_instances_late_background_subscription_is_not_forwarded() {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let client = ClientId::new(1);
    test.connect(&[client]);
    let context = test.peer_context(1, 1, "pane-events");
    test.load(context).unwrap();
    // The registration exactly as the headless instance sent it.
    let (subscriptions, instance) = test
        .receiver::<PluginInstruction>()
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            PluginInstruction::PluginSubscribedToEvents(id, _, _, Some(events), instance, ..)
                if id == plugin =>
            {
                Some((events, instance))
            },
            _ => None,
        })
        .expect("a headless plugin registers its background subscriptions");
    let screen = test.receiver::<ScreenInstruction>();
    let forwarded = || {
        screen
            .try_iter()
            .filter(|(instruction, _)| {
                matches!(instruction,
                    ScreenInstruction::UpdateBackgroundPluginSubscriptions(id, ..) if *id == plugin)
            })
            .count()
    };
    let _ = forwarded();

    test.bridge
        .forward_background_subscriptions(plugin, client, subscriptions.clone(), instance);
    assert_eq!(
        forwarded(),
        1,
        "the live instance's registration is forwarded"
    );

    test.bridge.reload_plugin_with_id(plugin).unwrap();
    test.bridge
        .forward_background_subscriptions(plugin, client, subscriptions.clone(), instance);
    assert_eq!(
        forwarded(),
        0,
        "the retired instance's late registration must not reach the screen"
    );

    // The replacement is a new instance, and its own registrations still go through.
    test.finish_reload(plugin);
    let replacement = test.instance_id(plugin, client);
    assert_ne!(replacement, instance);
    test.bridge
        .forward_background_subscriptions(plugin, client, subscriptions, replacement);
    assert_eq!(forwarded(), 1);
    test.bridge.unload_plugin(plugin).unwrap();
}

/// A client attaching while a reload is in flight adds its instance to that reload's load: it
/// must not supersede it, or the reload's failure arrives stale and is dropped unreported.
#[test]
fn a_client_attaching_during_a_reload_leaves_the_reloads_failure_current() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    test.bridge.add_client(ClientId::new(1)).unwrap();
    let context = test.peer_context(1, 1, "ready");
    let manifest = context.plugin_config.path.join("plugin.kdl");
    test.load(context).unwrap();
    fail_load(&manifest, true);
    // The executor is held, so the reload is still in flight when the client attaches.
    let release = test.hold_executor(id);
    test.bridge.reload_plugin_with_id(id).unwrap();
    test.bridge.add_client(ClientId::new(2)).unwrap();
    release.send(()).unwrap();

    let plugins = test.receiver::<PluginInstruction>();
    let deadline = std::time::Instant::now() + rv::default_timeout();
    let (load_id, generation, instance_id, error) = loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        match plugins
            .recv_timeout(remaining)
            .map(|(instruction, _)| instruction)
        {
            Ok(PluginInstruction::ManifestPrepared(ticket)) => {
                test.bridge.manifest_prepared(ticket).unwrap()
            },
            Ok(PluginInstruction::PluginFailed {
                plugin_id,
                load_id,
                generation,
                instance_id,
                error,
                failed_to_load: true,
                ..
            }) if plugin_id == id => break (load_id, generation, instance_id, error),
            Ok(_) => {},
            Err(error) => panic!("the reload's failure never arrived: {error}"),
        }
    };
    assert!(error.contains("replacement failed"), "{error}");
    assert!(
        test.bridge.load_is_current(id, load_id.unwrap()),
        "the attach superseded the reload, so its failure is dropped as stale"
    );
    let screen = test.receiver::<ScreenInstruction>();
    let _ = screen.try_iter().count();
    test.bridge
        .plugin_failed(id, load_id, generation, instance_id, error, true)
        .unwrap();
    assert!(
        screen
            .try_iter()
            .any(|(instruction, _)| matches!(instruction,
            ScreenInstruction::UpdatePluginLoadingStage(_, indication) if indication.is_error())),
        "the reload's failure is shown in the plugin's pane"
    );
    test.bridge.unload_plugin(id).unwrap();
}

#[test]
fn pane_preparation_publishes_before_a_newer_reload_or_retirement() {
    for retire in [false, true] {
        let mut test = TestBridge::new();
        let plugin = PluginId::new(7);
        let mut newer = test.peer_context(7, 1, "idle");
        let location = RunPluginLocation::File(yinz_test_support::stage_sdk_peer(
            test._dirs[0].path(),
            "ready",
            "pane",
        ));
        let config = test
            .bridge
            .select_plugin(&RunPlugin {
                location,
                ..Default::default()
            })
            .unwrap();
        let mut older = LoadingContext::new(
            &test.bridge,
            None,
            config,
            plugin,
            ClientId::new(1),
            None,
            Size { rows: 5, cols: 20 },
        )
        .unwrap();
        for context in [&mut older, &mut newer] {
            context.runner = context
                .registry
                .select(&mut context.plugin_config, None)
                .unwrap()
                .unwrap();
        }
        older.pane_ticket = Some(PaneTicket {
            load_id: 1,
            reload: true,
        });
        newer.pane_ticket = Some(PaneTicket {
            load_id: 2,
            reload: true,
        });
        let panes = test.bridge.panes.clone();
        panes.lock().unwrap().reload(plugin, 1);
        let (to_screen, screen) = channels::bounded(0);
        let senders = ThreadSenders {
            context: Some(crate::test_env::test_context()),
            launches: Default::default(),
            to_screen: Some(SenderWithContext::new(to_screen)),
            ..test.bridge.senders.clone()
        };
        let older_senders = senders.clone();
        let first = std::thread::spawn(move || older.declare_pane(&older_senders).unwrap());
        // A rendezvous send parks the older preparation at publication, without taking its message.
        let mut select = channels::Select::new();
        select.recv(&screen);
        select
            .ready_timeout(rv::remaining(Duration::from_secs(10)))
            .unwrap();
        drop(select);
        let publication_holds_ledger = panes.try_lock().is_err();
        let newer_panes = panes.clone();
        let second = std::thread::spawn(move || {
            if retire {
                let mut ledger = newer_panes.lock().unwrap();
                let effects = ledger.retire(plugin, false);
                send_effects(&senders, effects);
            } else {
                newer_panes.lock().unwrap().reload(plugin, 2);
                assert!(newer.declare_pane(&senders).unwrap());
            }
        });
        let added = screen
            .recv_timeout(rv::remaining(Duration::from_secs(10)))
            .unwrap()
            .0;
        let removed = screen
            .recv_timeout(rv::remaining(Duration::from_secs(10)))
            .unwrap()
            .0;
        assert!(first.join().unwrap());
        second.join().unwrap();
        assert!(
            publication_holds_ledger,
            "another transition could overtake the parked publication"
        );
        assert!(
            matches!(added, ScreenInstruction::AddPlugin(request) if request.plugin_id == plugin)
        );
        if retire {
            assert!(matches!(removed, ScreenInstruction::PluginUnloaded(id) if id == plugin));
            assert!(!panes.lock().unwrap().contains(plugin));
        } else {
            assert!(
                matches!(removed, ScreenInstruction::PluginPaneless { plugin_id, .. } if plugin_id == plugin)
            );
            assert_eq!(
                panes.lock().unwrap().surface(plugin),
                Some(Surface::Headless)
            );
        }
    }
}

/// An instance's guest lock, held from another thread the way a guest call that will not return
/// holds it, for at most [`yinz_test_support::default_timeout`].
struct HeldGuest {
    release: std::sync::mpsc::Sender<()>,
    outlasted: Arc<AtomicBool>,
    holder: Option<std::thread::JoinHandle<()>>,
}

impl HeldGuest {
    fn hold(instance: Arc<Mutex<RunningPlugin>>) -> Self {
        let (locked, held) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let outlasted = Arc::new(AtomicBool::new(false));
        let gave_up = outlasted.clone();
        let holder = std::thread::spawn(move || {
            let guard = instance.lock().unwrap();
            locked.send(()).unwrap();
            if released
                .recv_timeout(yinz_test_support::default_timeout())
                .is_err()
            {
                // Recorded before the lock goes, so whatever was waiting for it sees this.
                gave_up.store(true, Ordering::SeqCst);
            }
            drop(guard);
        });
        held.recv_timeout(rv::default_timeout()).unwrap();
        Self {
            release,
            outlasted,
            holder: Some(holder),
        }
    }

    /// Let the lock go, answering whether it was still held: that nothing had to wait it out.
    fn release(mut self) -> bool {
        let _ = self.release.send(());
        if let Some(holder) = self.holder.take() {
            holder.join().unwrap();
        }
        !self.outlasted.load(Ordering::SeqCst)
    }
}

/// A guest call has no time limit, and only the plugin thread can deliver the cancellation that
/// stops one, so nothing the plugin thread does may wait for an instance's guest lock. A config
/// reload, a permission grant, a permission answer and a worker message all reach a busy
/// instance here without it - and what they change still lands before its next callback, with
/// the config change reported once.
#[test]
fn plugin_thread_handlers_never_wait_for_a_busy_guest() {
    busy_handlers(false);
}
#[test]
fn steel_busy_permission_handlers() {
    busy_handlers(true);
}
fn busy_handlers(prompt: bool) {
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let client = ClientId::new(1);
    let context = if prompt {
        test.context(
            1,
            1,
            r#"
(yinz-declare-pane)
(define theme "none")
(define changes 0)
(define (load config) (yinz-command (hash "Subscribe" (list "PluginConfigurationChanged"))))
(define (update event)
  (when (and (hash? event) (hash-contains? event "PluginConfigurationChanged"))
    (set! theme (hash-ref (hash-ref event "PluginConfigurationChanged") "theme"))
    (set! changes (+ changes 1)))
  #t)
(define (render rows cols) (string-append "size " theme "/" (number->string changes) ";"))
"#,
        )
    } else {
        test.peer_context(1, 1, "theme")
    };
    let source = context
        .plugin_config
        .local_manifest()
        .map(|m| m.identity())
        .unwrap_or_else(|| context.plugin_config.path.clone());
    test.load(context).unwrap();
    test.settle(plugin);
    let _ = frames(&mut test, plugin);

    let instance = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(plugin, Some(client))
        .unwrap();
    let instance_id = test.instance_id(plugin, client);
    let (shutdown, _shutdown_receiver) = tokio::sync::mpsc::channel(1);

    let busy = HeldGuest::hold(instance.clone());
    if prompt {
        test.bridge
            .grant_permissions_to_location(
                Url::from_file_path(&source).unwrap().as_str(),
                vec![PermissionType::ReadApplicationState],
                shutdown.clone(),
            )
            .unwrap();
    }
    let mut aliases = PluginAliases::default();
    aliases.aliases.insert(
        "busy".into(),
        RunPlugin {
            location: RunPluginLocation::File(source.clone()),
            configuration: PluginUserConfiguration::new(BTreeMap::from([(
                "theme".to_owned(),
                "light".to_owned(),
            )])),
            ..Default::default()
        },
    );
    // Twice with the same table: the second is no change.
    for _ in 0..2 {
        test.bridge
            .detect_and_notify_plugin_config_changes(&aliases, shutdown.clone())
            .unwrap();
    }
    if prompt {
        test.bridge
            .request_permissions(
                plugin,
                instance_id,
                client,
                vec![PermissionType::RunCommands],
                shutdown.clone(),
            )
            .unwrap();
        let token = *test.bridge.permission_requests.keys().next().unwrap();
        test.bridge
            .answer_permissions(
                token,
                PermissionStatus::Granted,
                Some(test._dirs[0].path().join("permissions.kdl")),
                shutdown.clone(),
            )
            .unwrap();
    }
    test.bridge
        .post_messages_to_plugin_worker(
            plugin,
            client,
            "absent".into(),
            vec![("message".into(), "payload".into())],
        )
        .unwrap();
    assert!(
        busy.release(),
        "the plugin thread waited for a busy guest's lock"
    );

    test.settle(plugin);
    if prompt {
        let permissions = instance
            .lock()
            .unwrap()
            .env()
            .permissions
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_default();
        assert_eq!(
            permissions,
            HashSet::from([
                PermissionType::ReadApplicationState,
                PermissionType::RunCommands
            ])
        );
    }
    let drawn = frames(&mut test, plugin);
    assert_eq!(drawn.last().map(String::as_str), Some("size light/1"));
    assert!(
        drawn.iter().all(|frame| !frame.ends_with("/2")),
        "{drawn:?}"
    );
    test.bridge.unload_plugin(plugin).unwrap();
}

#[test]
fn client_timezone_broadcast_and_subscription_replay_preserve_recipient_context() {
    for shared in [false, true] {
        let mut test = TestBridge::new();
        let id = PluginId::new(1);
        let owner = ClientId::new(1);
        let subject = ClientId::new(2);
        let mut context = test.peer_context(1, 1, "events");
        if shared {
            context
                .plugin_config
                .initial_userspace_configuration
                .insert("shared", "true");
        }
        test.load(context).unwrap();
        if shared {
            test.bridge.shared_plugin_ids.insert(id);
        }
        test.connect(&[owner, subject]);
        let event = Event::ClientTimezoneChanged {
            client_id: subject,
            timezone: Some("Asia/Kolkata".into()),
        };
        let (instance, generation) = {
            let map = test.bridge.plugin_map.lock().unwrap();
            let plugin = map.get_running_plugin(id, Some(owner)).unwrap();
            let plugin = plugin.lock().unwrap();
            plugin
                .env()
                .subscriptions
                .lock()
                .unwrap()
                .insert(EventType::ClientTimezoneChanged);
            assert_eq!(
                check_event_permission(plugin.env(), &event),
                (PermissionStatus::Granted, None)
            );
            (plugin.instance_id, plugin.generation())
        };
        frames(&mut test, id);
        let (shutdown, _) = tokio::sync::mpsc::channel(1);
        test.bridge
            .update_plugins(vec![(None, None, event.clone())], shutdown.clone())
            .unwrap();
        test.settle(id);
        let rendered = frames(&mut test, id);
        assert!(!rendered.is_empty());
        assert!(
            rendered
                .iter()
                .all(|frame| frame == "size 1:2:\"Asia/Kolkata\""),
            "{rendered:?}"
        );
        test.bridge.cache_plugin_events(id);
        test.bridge
            .client_timezone_snapshot(
                id,
                owner,
                instance,
                generation,
                vec![Event::ClientTimezoneChanged {
                    client_id: subject,
                    timezone: None,
                }],
                shutdown.clone(),
            )
            .unwrap();
        test.bridge
            .apply_cached_events(vec![id], true, shutdown.clone())
            .unwrap();
        test.settle(id);
        assert!(frames(&mut test, id)
            .iter()
            .any(|frame| frame == "size 1:2:null"));
        test.bridge.plugin_map.lock().unwrap().retire_instances(id);
        test.bridge
            .client_timezone_snapshot(id, owner, instance, generation, vec![event], shutdown)
            .unwrap();
        test.settle(id);
        assert!(
            frames(&mut test, id).is_empty(),
            "retired instance received a snapshot"
        );
    }
}

/// The web plugin's target is recorded through this hook, so it must name the id before guest
/// initialization is queued, and name an instance that is already running.
#[test]
fn a_background_start_announces_its_id_before_the_guest_initializes() {
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    let id = PluginId::new(test.bridge.next_plugin_id);
    test.bridge.plugin_executor.register_plugin(id);
    let release = test.hold_executor(id);
    let path = yinz_test_support::stage_sdk_peer(test._dirs[0].path(), "transport", "");
    let declaration = RunPluginOrAlias::RunPlugin(RunPlugin {
        location: RunPluginLocation::File(path),
        ..Default::default()
    });
    let map = test.bridge.plugin_map.clone();
    let mut announced = None;
    let (started, _) = test
        .bridge
        .start_background_plugin_then(declaration.clone(), client, true, |id| {
            assert!(
                map.lock().unwrap().list_plugins().is_empty(),
                "announced before any instance exists"
            );
            announced = Some(id);
        })
        .unwrap();
    assert_eq!(started, id);
    assert_eq!(announced, Some(id));
    assert!(
        test.bridge
            .loading_plugins
            .iter()
            .any(|(loading, _)| *loading == id),
        "the load is queued behind the held executor"
    );
    release.send(()).unwrap();
    finish_manifest(&mut test, id);

    let mut again = None;
    let (existing, _) = test
        .bridge
        .start_background_plugin_then(declaration, client, true, |id| again = Some(id))
        .unwrap();
    assert_eq!(existing, id);
    assert_eq!(again, Some(id), "a running instance is announced too");
    test.bridge.unload_plugin(id).unwrap();
}

use loader_tests::manifest_runner::finish_manifest;

fn external_web(mode: &str, permissions: &str) -> (TestBridge, PluginId, u64) {
    let mut test = TestBridge::new();
    let path = yinz_test_support::stage_sdk_peer(test._dirs[0].path(), mode, permissions);
    let client = ClientId::new(1);
    test.connect(&[client]);
    let site = yinz_types::web::SiteHandle::default();
    test.bridge.web = crate::web_host::WebHost::new(Some(site.clone()));
    let mut requests = crate::web_requests::WebRequests::new(
        Some(yinz_bus::web::WebPluginParams {
            plugin: RunPluginOrAlias::RunPlugin(RunPlugin {
                location: RunPluginLocation::File(path),
                ..Default::default()
            }),
            site,
            application: Default::default(),
        }),
        &test.bridge.web,
    );
    requests.activate(&mut test.bridge, client);
    let id = test.bridge.web.target().unwrap();
    finish_manifest(&mut test, id);
    let generation = test.bridge.web.selected(id).unwrap();
    (test, id, generation)
}

#[test]
fn external_fixture_web_publish_denial_is_recoverable() {
    let (mut test, plugin, generation) = external_web("transport", "");
    let witness = test.witness();
    witness.watch(&[Cmd::Subscribe]);
    let (_slot, _reply) = web_transport_request(&test, plugin, generation, 1, "/api/denied");
    test.wait_for_executor(plugin);
    assert_eq!(witness.snapshot().checked.len(), 1);
    assert_eq!(test.bridge.web.selected(plugin), Some(generation));
    test.bridge.unload_plugin(plugin).unwrap();
}

// Steel timer exception propagation is specific to the evaluator's deferred adapter.
fn steel_timer_fixture(
    source: &str,
    site: yinz_types::web::SiteHandle,
) -> (TestBridge, PluginId, u64) {
    let mut test = TestBridge::new();
    test.bridge.web = crate::web_host::WebHost::new(Some(site));
    let id = PluginId::new(501);
    test.bridge.web.set_target(Some(id));
    test.connect(&[ClientId::new(1)]);
    let context = test.context(501, 1, source);
    test.load(context).unwrap();
    let instance = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, None)
        .unwrap();
    let plugin = instance.lock().unwrap();
    *plugin.env().permissions.lock().unwrap() = Some(HashSet::from([
        yinz_types::data::PermissionType::RunCommands,
    ]));
    let generation = plugin.generation().unwrap();
    drop(plugin);
    (test, id, generation)
}
fn web_transport_request(
    test: &TestBridge,
    plugin: PluginId,
    generation: u64,
    id: u64,
    path: &str,
) -> (
    yinz_bus::web::ReplySlot,
    tokio::sync::oneshot::Receiver<yinz_types::web::WebReply>,
) {
    let (slot, receiver) = yinz_bus::web::ReplySlot::new();
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge.plugin_web(
        plugin,
        generation,
        Box::new(yinz_types::web::WebRequest {
            id,
            method: yinz_types::web::WebMethod::Get,
            path: path.into(),
            segments: path
                .trim_matches('/')
                .split('/')
                .filter(|part| !part.is_empty())
                .map(str::to_owned)
                .collect(),
            query: vec![],
            headers: vec![],
            body: None,
            auth: yinz_types::web::WebAuth {
                session: "public".into(),
                label: "fixture".into(),
            },
            deadline_ms: i64::MAX,
        }),
        slot.clone(),
        shutdown,
    );
    (slot, receiver)
}
#[test]
fn web_transport_real_host_reply_detached_actor_and_capacity_recovery() {
    use yinz_types::web::WebReply;
    let (test, plugin, generation) = external_web("transport", r#"permissions "RunCommands""#);
    let w = test.witness();
    w.watch(&[Cmd::HttpRespond]);
    let (_, mut first) = web_transport_request(&test, plugin, generation, 1, "/api/echo");
    test.wait_for_executor(plugin);
    let WebReply::Response(first) = first.try_recv().unwrap() else {
        panic!("missing response")
    };
    let body: serde_json::Value = serde_json::from_str(&first.body).unwrap();
    assert_eq!(body["count"], 1);
    assert_eq!(body["request"]["client"], 1);
    test.connect(&[]);
    let (_, mut detached) = web_transport_request(&test, plugin, generation, 2, "/api/echo");
    test.wait_for_executor(plugin);
    let WebReply::Response(detached) = detached.try_recv().unwrap() else {
        panic!("missing detached response")
    };
    let body: serde_json::Value = serde_json::from_str(&detached.body).unwrap();
    assert!(body["request"]["client"].is_null());
    assert_eq!(body["request"]["attached"], false);
    let pair = w.snapshot();
    assert_eq!(pair.checked.len(), 2);
    for c in &pair.checked {
        assert!(c.origin.at("Web"));
        assert_eq!(
            (c.origin.site().generation, c.origin.site().actor),
            (Some(generation), ClientId::new(1))
        );
    }
    let mut pending = Vec::new();
    for id in 10..74 {
        pending.push(web_transport_request(
            &test,
            plugin,
            generation,
            id,
            "/api/pending",
        ));
    }
    test.wait_for_executor(plugin);
    let (_, mut busy) = web_transport_request(&test, plugin, generation, 74, "/api/pending");
    test.wait_for_executor(plugin);
    assert!(matches!(
        busy.try_recv().unwrap(),
        WebReply::Unavailable {
            retry_after_s: 2,
            ..
        }
    ));
    // Closing the HTTP receiver releases capacity on the next delivery.
    drop(pending.remove(0));
    let (_, mut flush) = web_transport_request(&test, plugin, generation, 75, "/api/flush");
    test.wait_for_executor(plugin);
    assert!(matches!(flush.try_recv().unwrap(), WebReply::Response(_)));
    for (_, mut receiver) in pending {
        assert!(matches!(
            receiver.try_recv().unwrap(),
            WebReply::Response(_)
        ));
    }
    {
        let instance = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(plugin, None)
            .unwrap();
        let instance = instance.lock().unwrap();
        assert!(instance.env().web_pending.lock().unwrap().is_empty());
        assert_eq!(instance.env().client_id, ClientId::new(1));
    }
    drop(test);
    let r = w.snapshot();
    r.clean();
    for c in &r.checked {
        r.verify(c);
    }
    let (test, plugin, g) = external_web("transport", r#"permissions "RunCommands""#);
    let w = test.witness();
    w.watch(&[Cmd::HttpRespond]);
    let actor = probe_client();
    test.connect(&[actor, ClientId::new(1)]);
    {
        let p = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(plugin, None)
            .unwrap();
        p.lock()
            .unwrap()
            .env_mut()
            .plugin_config
            .initial_userspace_configuration
            .insert("shared", "true");
    }
    let (_, mut echo) = web_transport_request(&test, plugin, g, 1, "/api/echo");
    test.wait_for_executor(plugin);
    let WebReply::Response(reply) = echo.try_recv().unwrap() else {
        panic!("shared echo")
    };
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&reply.body).unwrap()["request"]["client"],
        2
    );
    assert_eq!(
        test.bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(plugin, None)
            .unwrap()
            .lock()
            .unwrap()
            .env()
            .client_id,
        ClientId::new(1)
    );
    drop(test);
    let r = w.snapshot();
    r.clean();
    let o = r.one(Cmd::HttpRespond, "Web");
    assert_eq!((o.site().generation, o.site().actor), (Some(g), actor));
}
#[test]
fn web_transport_reload_fences_queued_delivery_and_closes_cloned_slots() {
    use yinz_types::web::WebReply;
    let (mut test, plugin, generation) = external_web("transport", r#"permissions "RunCommands""#);
    let old_instance = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(plugin, None)
        .unwrap();
    let (slot, mut pending) = web_transport_request(&test, plugin, generation, 1, "/api/pending");
    test.wait_for_executor(plugin);
    let gate = test.hold_executor(plugin);
    let (_, mut queued) = web_transport_request(&test, plugin, generation, 2, "/api/echo");
    test.bridge.reload_plugin_with_id(plugin).unwrap();
    assert!(matches!(
        pending.try_recv().unwrap(),
        WebReply::Unavailable { .. }
    ));
    assert!(slot.is_closed());
    gate.send(()).unwrap();
    finish_manifest(&mut test, plugin);
    assert!(matches!(
        queued.try_recv().unwrap(),
        WebReply::Unavailable { .. }
    ));
    let replacement = test.bridge.web.selected(plugin).unwrap();
    assert_ne!(replacement, generation);
    let (_, mut old) = web_transport_request(&test, plugin, generation, 1, "/api/echo");
    test.wait_for_executor(plugin);
    assert!(matches!(
        old.try_recv().unwrap(),
        WebReply::Unavailable { .. }
    ));
    let (_, mut reused) = web_transport_request(&test, plugin, replacement, 1, "/api/pending");
    test.wait_for_executor(plugin);
    crate::yinz_exports::run_plugin_command(
        old_instance.lock().unwrap().env_mut(),
        yinz_types::data::PluginCommand::HttpRespond {
            request_id: 1,
            response: "invalid stale response".into(),
        },
    )
    .unwrap();
    assert!(matches!(
        reused.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    let (_, mut flush) = web_transport_request(&test, plugin, replacement, 2, "/api/flush");
    test.wait_for_executor(plugin);
    assert!(matches!(reused.try_recv().unwrap(), WebReply::Response(_)));
    assert!(matches!(flush.try_recv().unwrap(), WebReply::Response(_)));
}
#[test]
fn web_transport_crash_fails_request_and_releases_other_waiters() {
    use yinz_types::web::WebReply;
    let (test, plugin, generation) = external_web("transport", r#"permissions "RunCommands""#);
    let (_, mut pending) = web_transport_request(&test, plugin, generation, 1, "/api/pending");
    let (_, mut crash) = web_transport_request(&test, plugin, generation, 2, "/api/crash");
    test.wait_for_executor(plugin);
    assert!(matches!(crash.try_recv().unwrap(), WebReply::Failed(_)));
    assert!(matches!(
        pending.try_recv().unwrap(),
        WebReply::Unavailable { .. }
    ));
    assert_eq!(test.bridge.web.selected(plugin), None);
    let (slot, mut rejected) =
        web_transport_request(&test, PluginId::new(9999), generation, 3, "/api/echo");
    assert!(matches!(
        rejected.try_recv().unwrap(),
        WebReply::Unavailable { .. }
    ));
    assert!(slot.is_closed());
}

#[test]
fn web_agents_generation_replacement_fences_a_real_outstanding_native_reply() {
    let (mut test, plugin, generation) = external_web(
        "agents",
        r#"permissions "RunCommands" "ReadApplicationState""#,
    );
    let mut tagged = crate::yinz_exports::web_agents::tests::live(
        "local",
        yinz_types::agent::AgentState::Idle,
        true,
    );
    tagged
        .pane
        .metadata
        .insert("swamp.issue".into(), "held-generation".into());
    let next_call = |test: &TestBridge| loop {
        let (instruction, _) = test
            .receiver::<PluginInstruction>()
            .recv_timeout(rv::default_timeout())
            .unwrap();
        if let PluginInstruction::Web(yinz_bus::web::WebInstruction::AgentView(call)) = instruction
        {
            break *call;
        }
    };
    let next_snapshot = |test: &TestBridge| loop {
        let (instruction, _) = test
            .receiver::<ScreenInstruction>()
            .recv_timeout(rv::default_timeout())
            .unwrap();
        if let ScreenInstruction::WebLiveAgents { reply } = instruction {
            break reply;
        }
    };
    let deliver = |test: &mut TestBridge, expected: Option<&str>| {
        loop {
            let (instruction, _) = test
                .receiver::<PluginInstruction>()
                .recv_timeout(rv::default_timeout())
                .unwrap();
            let (id, client, generation, event, reply) = match instruction {
                PluginInstruction::PluginEvent(id, client, generation, event) => {
                    (id, client, generation, event, None)
                },
                PluginInstruction::PluginReply(id, client, generation, event, reply) => {
                    (id, client, generation, event, Some(reply))
                },
                _ => continue,
            };
            if !matches!(&event,Event::CustomMessage(name,_) if name=="agent-view-response") {
                continue;
            }
            let Event::CustomMessage(_, payload) = &event else {
                unreachable!()
            };
            let value: serde_json::Value = serde_json::from_str(payload).unwrap();
            let row = &value["reply"]["ok"]["agents"][0];
            assert_eq!(row["id"], tagged.id);
            assert_eq!(row["pane_annotations"]["swamp.issue"].as_str(), expected);
            let (shutdown, _) = tokio::sync::mpsc::channel(1);
            test.bridge
                .plugin_replies(id, generation, vec![(client, event, reply)], shutdown)
                .unwrap();
            break;
        }
        test.wait_for_executor(plugin);
    };
    let tasks = crate::update_quiescence::NativeTasks::default();
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    let (_, mut old) = web_transport_request(&test, plugin, generation, 1, "/api/native");
    test.wait_for_executor(plugin);
    let call = next_call(&test);
    assert_eq!(call.generation, Some(generation));
    let job = crate::web_agent_tasks::dispatch(
        call,
        false,
        &tasks,
        test.bridge.senders.clone(),
        test.bridge.data_access.clone(),
        shutdown.clone(),
    )
    .unwrap();
    let release = next_snapshot(&test);
    let path = test._dirs[0].path().join("agents/plugin.kdl");
    let manifest = std::fs::read_to_string(&path).unwrap();
    std::fs::write(path, manifest.replace(" \"ReadApplicationState\"", "")).unwrap();
    // Hold the actual native read across replacement, rather than fabricating its response.
    test.bridge.reload_plugin_with_id(plugin).unwrap();
    finish_manifest(&mut test, plugin);
    assert!(matches!(
        old.try_recv().unwrap(),
        yinz_types::web::WebReply::Unavailable { .. }
    ));
    let replacement = test.bridge.web.selected(plugin).unwrap();
    assert_ne!(replacement, generation);
    let (_, mut new) = web_transport_request(&test, plugin, replacement, 1, "/api/native");
    test.wait_for_executor(plugin);
    let call = next_call(&test);
    assert_eq!(call.generation, Some(replacement));
    release.send(vec![tagged.clone()]).unwrap();
    yinz_bus::global_async_runtime::get_tokio_runtime()
        .block_on(async { tokio::time::timeout(rv::default_timeout(), job).await })
        .expect("native web reply before teardown")
        .unwrap();
    deliver(&mut test, Some("held-generation"));
    assert!(
        matches!(
            new.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ),
        "old native completion cannot answer reused correlation in a new generation"
    );
    let job = crate::web_agent_tasks::dispatch(
        call,
        false,
        &tasks,
        test.bridge.senders.clone(),
        test.bridge.data_access.clone(),
        shutdown,
    )
    .unwrap();
    next_snapshot(&test).send(vec![tagged.clone()]).unwrap();
    yinz_bus::global_async_runtime::get_tokio_runtime()
        .block_on(async { tokio::time::timeout(rv::default_timeout(), job).await })
        .expect("native web reply before teardown")
        .unwrap();
    deliver(&mut test, None);
    let yinz_types::web::WebReply::Response(response) = new.try_recv().unwrap() else {
        panic!("native response")
    };
    let body: serde_json::Value = serde_json::from_str(&response.body).unwrap();
    assert_eq!(body["ok"]["agents"][0]["id"], tagged.id);
    assert!(body["ok"]["agents"][0].get("pane_annotations").is_none());
}

#[test]
fn web_sdk_real_host_sync_deferred_and_detached_actor() {
    use yinz_types::web::WebReply;
    let (mut test, plugin, generation) = external_web("transport", r#"permissions "RunCommands""#);
    let (_, mut first) = web_transport_request(&test, plugin, generation, 1, "/api/sync");
    test.wait_for_executor(plugin);
    let WebReply::Response(first) = first.try_recv().unwrap() else {
        panic!("missing SDK response")
    };
    let body: serde_json::Value = serde_json::from_str(&first.body).unwrap();
    assert_eq!(body["client"], 1);
    test.connect(&[]);
    let (_, mut detached) = web_transport_request(&test, plugin, generation, 2, "/api/sync");
    test.wait_for_executor(plugin);
    let WebReply::Response(detached) = detached.try_recv().unwrap() else {
        panic!("missing detached response")
    };
    let body: serde_json::Value = serde_json::from_str(&detached.body).unwrap();
    assert_eq!(body["attached"], false);
    let (_, mut failure) = web_transport_request(&test, plugin, generation, 3, "/api/failure");
    test.wait_for_executor(plugin);
    let WebReply::Response(failure) = failure.try_recv().unwrap() else {
        panic!("missing failure response")
    };
    assert_eq!(failure.status, 500);
    assert!(!failure.body.contains("private"));
    // Explicit timer delivery keeps this fixture independent of host scheduling.
    let (_, mut deferred) = web_transport_request(&test, plugin, generation, 4, "/api/timer");
    test.wait_for_executor(plugin);
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge
        .update_plugins(
            vec![(
                Some(plugin),
                None,
                Event::Timer(yinz_types::units::FractionalSeconds::new(1.0)),
            )],
            shutdown,
        )
        .unwrap();
    test.wait_for_executor(plugin);
    let WebReply::Response(deferred) = deferred.try_recv().unwrap() else {
        panic!("missing deferred response")
    };
    assert_eq!(deferred.body, "deferred");
    test.bridge.unload_plugin(plugin).unwrap();
}

#[test]
fn web_sdk_timer_failure_keeps_generation_publication_and_concurrent_requests_alive() {
    use yinz_types::web::{SiteHandle, WebReply};
    let site = SiteHandle::default();
    let (mut test, plugin, generation) = steel_timer_fixture(
        r#"
      (define held (yinz-deferred))
      (yinz-web-route "GET" "/api/publish" (lambda (_)
        (yinz-web-page "/" "text/html; charset=utf-8" (lambda () (yinz-h "p" (hash) "published")))
        (yinz-web-text "published")))
      (yinz-web-route "GET" "/api/wait" (lambda (_) (yinz-then held (lambda (_) (yinz-web-text "concurrent")))))
      (yinz-web-route "GET" "/api/bad" (lambda (_)
        (yinz-then (yinz-after 0 (lambda () (error "private host timer failure")))
          (lambda (_) (yinz-web-text "unexpected")))))
      (yinz-web-route "GET" "/api/finish" (lambda (_) (yinz-resolve! held #t) (yinz-web-text "healthy")))
    "#,
        site.clone(),
    );
    let instance = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(plugin, None)
        .unwrap();
    let (_, mut publication) = web_transport_request(&test, plugin, generation, 1, "/api/publish");
    test.wait_for_executor(plugin);
    assert!(matches!(
        publication.try_recv().unwrap(),
        WebReply::Response(_)
    ));
    let published = site.current().expect("page published");
    assert_eq!(published.generation, generation);
    assert_eq!(published.pages["/"].bytes.as_ref(), b"<p>published</p>");
    let (_, mut concurrent) = web_transport_request(&test, plugin, generation, 2, "/api/wait");
    let (_, mut failure) = web_transport_request(&test, plugin, generation, 3, "/api/bad");
    test.wait_for_executor(plugin);
    assert!(matches!(
        concurrent.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    // Use normal host event routing with a zero-duration guest timer; no timing sleep is needed.
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge
        .update_plugins(
            vec![(
                Some(plugin),
                None,
                Event::Timer(yinz_types::units::FractionalSeconds::new(0.0)),
            )],
            shutdown,
        )
        .unwrap();
    test.wait_for_executor(plugin);
    let WebReply::Response(response) = failure.try_recv().unwrap() else {
        panic!("missing isolated 500")
    };
    assert_eq!(response.status, 500);
    assert_eq!(response.body, r#"{"error":{"code":"internal"}}"#);
    assert!(!instance.lock().unwrap().is_unavailable());
    assert_eq!(test.bridge.web.selected(plugin), Some(generation));
    assert!(Arc::ptr_eq(
        &published,
        &site.current().expect("publication survives")
    ));
    assert!(matches!(
        concurrent.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    let (_, mut healthy) = web_transport_request(&test, plugin, generation, 4, "/api/finish");
    test.wait_for_executor(plugin);
    for (receiver, body) in [(&mut concurrent, "concurrent"), (&mut healthy, "healthy")] {
        let WebReply::Response(response) = receiver.try_recv().unwrap() else {
            panic!("unaffected request unavailable")
        };
        assert_eq!(response.status, 200);
        assert_eq!(response.body, body);
    }
    let current = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(plugin, None)
        .unwrap();
    assert!(Arc::ptr_eq(&instance, &current));
    assert_eq!(current.lock().unwrap().generation(), Some(generation));
    test.bridge.unload_plugin(plugin).unwrap();
}

fn web_publisher(test: &TestBridge) -> RunPluginOrAlias {
    let dir = yinz_test_support::stage_sdk_peer(
        test._dirs[0].path(),
        "publisher",
        r#"permissions "RunCommands""#,
    );
    RunPluginOrAlias::RunPlugin(RunPlugin {
        location: RunPluginLocation::File(dir.join("plugin.kdl")),
        ..Default::default()
    })
}

/// A custom web plugin in the bridge's data directory. The builtin app needs a verified server
/// executable, so these tests of the host drive a Scheme plugin with a cached grant.
fn custom_web_plugin(test: &TestBridge, source: &str) -> RunPluginOrAlias {
    let path = test._dirs[0].path().join("custom-web.scm");
    std::fs::write(
        &path,
        format!(
            r#"(define (request-grants)
                 (yinz-command (hash "RequestPluginPermissions" '("RunCommands"))))
               {source}"#
        ),
    )
    .unwrap();
    let mut cache = PermissionCache::from_path(
        crate::test_env::test_paths()
            .permissions_cache()
            .to_path_buf(),
    );
    cache.grant(
        path.to_string_lossy().into_owned(),
        vec![PermissionType::RunCommands],
    );
    cache.write_to_file().unwrap();
    RunPluginOrAlias::RunPlugin(RunPlugin {
        location: RunPluginLocation::File(path),
        ..Default::default()
    })
}

#[test]
fn web_startup_restored_background_publishes_before_listener_activation() {
    web_restoration(false);
}
#[test]
fn web_startup_update_gate_reserves_before_resume_and_defers_activation() {
    web_restoration(true);
}
fn web_restoration(paused: bool) {
    use yinz_bus::web::WebPluginParams;
    use yinz_types::web::SiteHandle;
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    let site = SiteHandle::default();
    test.bridge.web = crate::web_host::WebHost::new(Some(site.clone()));
    let declaration = web_publisher(&test);
    let mut requests = crate::web_requests::WebRequests::new(
        Some(WebPluginParams {
            plugin: declaration.clone(),
            site: site.clone(),
            application: Default::default(),
        }),
        &test.bridge.web,
    );
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    let clipboard = crate::clipboard_history::start_worker(
        Arc::new(yinz_storage::plugin_data_store::PluginDataStore::new(
            test._dirs[0].path(),
        )),
        test.bridge.senders.clone(),
        shutdown,
    );
    let pause = paused.then(|| {
        crate::update_quiescence::Quiescence::initial(
            "web restoration".into(),
            &test.bridge,
            &clipboard,
        )
        .unwrap()
    });
    test.bridge.web.paused(paused);
    let id = test.bridge.next_plugin_id();
    test.bridge.plugin_executor.register_plugin(id);
    let release = (!paused).then(|| test.hold_executor(id));
    // This is the generic LoadBackgroundPlugin/reconciliation path used by migration,
    // deliberately without Activate or a before_load callback from the listener.
    let (restored, _) = test
        .bridge
        .start_background_plugin(declaration.clone(), client, true)
        .unwrap();
    assert_eq!(restored, id);
    assert_eq!(
        test.bridge
            .start_background_plugin(declaration, client, true)
            .unwrap()
            .0,
        id
    );
    assert!(test.bridge.web.is_target(id));
    if let Some(pause) = pause {
        requests.activate(&mut test.bridge, client);
        assert_eq!(
            test.bridge.web.status().unwrap().phase,
            yinz_types::web::ApplicationPhase::Paused
        );
        assert!(site.current().is_none());
        test.bridge.web.paused(false);
        pause.resume();
        requests.activate(&mut test.bridge, client);
    }
    if let Some(release) = release {
        release.send(()).unwrap();
    }
    finish_manifest(&mut test, id);
    let publication = site.current();
    assert!(
        publication
            .as_ref()
            .is_some_and(|site| site.lookup("/").is_some() && site.lookup("/login").is_some()),
        "restored configured publisher did not publish: {:?}",
        test.bridge.web
    );
    // Both calls above are a fixed batch behind the executor barrier. Reuse must not
    // allocate another identity, regardless of how long initialization takes.
    assert_eq!(test.bridge.next_plugin_id, 1);
}

#[test]
fn web_startup_listener_pins_alias_and_keeps_independent_background_ownership() {
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    let run = web_publisher(&test).get_run_plugin().unwrap();
    test.bridge
        .plugin_aliases
        .lock()
        .unwrap()
        .aliases
        .insert("web".into(), run);
    let alias = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
        "web",
        &None,
        Some(&test.bridge.plugin_aliases.lock().unwrap()),
        None,
    )
    .unwrap();
    let site = yinz_types::web::SiteHandle::default();
    test.bridge.web = crate::web_host::WebHost::new(Some(site.clone()));
    let mut requests = crate::web_requests::WebRequests::new(
        Some(yinz_bus::web::WebPluginParams {
            plugin: alias,
            site: site.clone(),
            application: Default::default(),
        }),
        &test.bridge.web,
    );
    test.bridge.plugin_aliases.lock().unwrap().aliases.insert(
        "web".into(),
        RunPlugin {
            location: RunPluginLocation::File("/missing-reconfigured-web/plugin.kdl".into()),
            ..Default::default()
        },
    );
    requests.activate(&mut test.bridge, client);
    let id = test.bridge.web.target().unwrap();
    finish_manifest(&mut test, id);
    assert!(site.current().unwrap().lookup("/").is_some());
    assert!(test.bridge.web.status().unwrap().ready());
    test.bridge
        .reconcile_background_plugins(Default::default(), client)
        .unwrap();
    assert_eq!(test.bridge.web.target(), Some(id));
    assert!(test.bridge.independent_plugin_ids.contains(&id));
}

#[test]
fn web_startup_peer_failure_keeps_primary_on_load_reload_and_attach() {
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client, ClientId::new(2)]);
    let site = yinz_types::web::SiteHandle::default();
    test.bridge.web = crate::web_host::WebHost::new(Some(site.clone()));
    let declaration = web_publisher(&test);
    let mut requests = crate::web_requests::WebRequests::new(
        Some(yinz_bus::web::WebPluginParams {
            plugin: declaration.clone(),
            site: site.clone(),
            application: Default::default(),
        }),
        &test.bridge.web,
    );
    let id = test.bridge.next_plugin_id();
    test.bridge.plugin_executor.register_plugin(id);
    let release = test.hold_executor(id);
    test.bridge
        .start_background_plugin(declaration, client, true)
        .unwrap();
    release.send(()).unwrap();
    let mut previous = None;
    for stage in 0..3 {
        if stage == 1 {
            test.bridge.reload_plugin_with_id(id).unwrap();
        } else if stage == 2 {
            test.bridge.add_client(ClientId::new(3)).unwrap();
        }
        test.wait_for_executor(id);
        let instructions: Vec<_> = test.receiver::<PluginInstruction>().try_iter().collect();
        for (instruction, _) in instructions {
            if let PluginInstruction::PluginFailed {
                plugin_id,
                load_id,
                generation,
                instance_id,
                error,
                failed_to_load,
                ..
            } = instruction
            {
                test.bridge
                    .plugin_failed(
                        plugin_id,
                        load_id,
                        generation,
                        instance_id,
                        error,
                        failed_to_load,
                    )
                    .unwrap();
            }
        }
        test.finish_reload(id);
        let status = test.bridge.web.status().unwrap();
        assert!(status.ready(), "stage {stage}: {status:?}");
        let generation = test.bridge.web.selected(id).unwrap();
        if stage == 1 {
            assert_ne!(previous, Some(generation));
        }
        if stage == 2 {
            assert_eq!(previous, Some(generation));
        }
        previous = Some(generation);
        assert_eq!(status.attempts, 1);
        assert_eq!(site.current().unwrap().generation, generation);
        assert!(site.current().unwrap().lookup("/").is_some());
        assert!(site.current().unwrap().lookup("/login").is_some());
        let rejection = status.publication_rejection.unwrap();
        assert_eq!(rejection.selected_generation, Some(generation));
        assert_ne!(rejection.attempted_generation, generation);
        assert_eq!(
            test.bridge.plugin_map.lock().unwrap().all_plugin_ids(),
            vec![(id, client)]
        );
        // The executor batch and all its failures have drained. These controlled pulses
        // cross the first retry boundary; a peer must neither schedule nor consume a retry.
        let starts = test.bridge.next_load_id;
        for _ in 0..8 {
            assert_eq!(
                test.bridge
                    .web
                    .pulse(std::time::Instant::now() + Duration::from_secs(2)),
                crate::web_startup::Action::None
            );
            requests.activate(&mut test.bridge, client);
        }
        assert_eq!(test.bridge.next_load_id, starts);
    }
    test.bridge.unload_plugin(id).unwrap();
}

#[test]
fn web_startup_peer_generic_failure_cleanup_and_survivor_requirement() {
    for (pre_registration, lose_primary) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let mut test = TestBridge::new();
        let id = PluginId::new(1);
        test.connect(&[ClientId::new(1), ClientId::new(2), ClientId::new(3)]);
        let context = test.peer_context(1, 1, "peer-failure");
        let path = context.plugin_config.path.join("peer");
        let done = yinz_test_support::Watched::new(None);
        let result = done.clone();
        test.bridge
            .plugin_executor
            .execute_for_plugin(id, move |senders, map, clients| {
                let mut loader = PluginLoader::new(context, senders, map.clone(), clients);
                loader.after_peer_snapshot = Some(Box::new(move || {
                    if lose_primary {
                        let instance = map
                            .lock()
                            .unwrap()
                            .get_running_plugin(id, Some(ClientId::new(1)))
                            .unwrap();
                        instance.lock().unwrap().mark_failed();
                        instance.lock().unwrap().dispose();
                        map.lock().unwrap().remove_matching_instance(id, &instance);
                    }
                    if pre_registration {
                        std::fs::remove_file(path).unwrap();
                    }
                }));
                *result.lock() = Some(loader.start_plugin());
            });
        done.wait_until("peer batch completed", rv::default_timeout(), |v| {
            v.as_ref().map(|_| ())
        });
        let result = done.lock().take().unwrap();
        if pre_registration && lose_primary {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("no available primary"));
        } else {
            result.unwrap();
        }
        let mut actual = test.bridge.all_plugin_ids();
        actual.sort();
        let mut expected = vec![];
        if !lose_primary {
            expected.push((id, ClientId::new(1)));
        }
        if !pre_registration {
            expected.push((id, ClientId::new(3)));
        }
        assert_eq!(actual, expected);
        test.bridge.unload_plugin(id).unwrap();
    }
}

#[test]
fn web_startup_peer_pending_primary_keeps_deadline_and_later_failure_retries() {
    use yinz_types::web::ApplicationPhase as Phase;
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client, ClientId::new(2)]);
    let declaration = custom_web_plugin(
        &test,
        r#"
(define pending (yinz-deferred))
(define (load config)
  (request-grants)
  (yinz-command (hash "HttpPublish" (hash "path" "/" "content_type" "text/plain; charset=utf-8" "body" "partial")))
  pending)
(define (pipe message) (yinz-reject! pending "primary deferred failed"))
"#,
    );
    let site = yinz_types::web::SiteHandle::default();
    test.bridge.web = crate::web_host::WebHost::new(Some(site.clone()));
    let mut requests = crate::web_requests::WebRequests::new(
        Some(yinz_bus::web::WebPluginParams {
            plugin: declaration,
            site: site.clone(),
            application: Default::default(),
        }),
        &test.bridge.web,
    );
    requests.activate(&mut test.bridge, client);
    let id = test.bridge.web.target().unwrap();
    test.finish_reload(id);
    for (i, _) in test.receiver::<PluginInstruction>().try_iter() {
        if let PluginInstruction::PluginFailed { error, .. } = i {
            panic!("unexpected initial failure: {error}");
        }
    }
    assert!(site.current().is_some());
    assert_eq!(test.bridge.web.status().unwrap().phase, Phase::Loading);
    assert_eq!(test.bridge.web.status().unwrap().attempts, 1);
    assert_eq!(
        test.bridge
            .web
            .pulse(std::time::Instant::now() + Duration::from_secs(2)),
        crate::web_startup::Action::None
    );
    test.pipe(id, "reject-primary-deferred");
    test.wait_for_executor(id);
    let mut failed = false;
    for (instruction, _) in test.receiver::<PluginInstruction>().try_iter() {
        if let PluginInstruction::PluginFailed {
            plugin_id,
            load_id,
            generation,
            instance_id,
            error,
            failed_to_load,
            ..
        } = instruction
        {
            assert!(generation.is_some());
            test.bridge
                .plugin_failed(
                    plugin_id,
                    load_id,
                    generation,
                    instance_id,
                    error,
                    failed_to_load,
                )
                .unwrap();
            failed = true;
        }
    }
    assert!(
        failed,
        "deferred primary failure must reach the plugin thread"
    );
    assert_eq!(test.bridge.web.status().unwrap().phase, Phase::Retrying);
    assert_eq!(
        test.bridge
            .web
            .pulse(std::time::Instant::now() + Duration::from_secs(3)),
        crate::web_startup::Action::Start
    );
    test.bridge.unload_plugin(id).unwrap();
}

/// Real supervised parents share a declaration, but only client 1 publishes. Every request
/// below goes through Steel's permission FIFO and the plugin-thread coordinator.
fn permission_web_fixture() -> (TestBridge, PluginId, crate::web_requests::WebRequests) {
    permission_web_fixture_with_prerequisites(true)
}
fn permission_web_fixture_with_prerequisites(
    granted: bool,
) -> (TestBridge, PluginId, crate::web_requests::WebRequests) {
    let mut test = TestBridge::new();
    test.connect(&[ClientId::new(1), ClientId::new(2)]);
    let source = test._dirs[0].path().join("permission-web.scm");
    std::fs::write(&source, r#"
(yinz-declare-pane)
(define answers 0)
(yinz-register-workers (hash "probe" (lambda (name payload)
  (define (done _) (yinz-command (hash "SetTimeout" 0)))
  (yinz-catch (yinz-then (yinz-wait-for-permissions '("ReadFiles")) done) done))))
(define (load config)
  (yinz-then (yinz-wait-for-permissions '("RunCommands")) (lambda (_)
    (when (= (hash-ref (yinz-command "GetPluginIds") "client_id") 1)
      (yinz-command (hash "HttpPublish" (hash "path" "/" "content_type" "text/plain; charset=utf-8" "body" "selected publication")))))))
(define (pipe message)
  (define (done _) (set! answers (+ answers 1)) #t)
  (yinz-catch (yinz-then (yinz-wait-for-permissions '("ReadFiles")) done) done))
(define (render rows cols) (string-append "size answers=" (number->string answers) ";"))
"#).unwrap();
    let mut cache = PermissionCache::from_path(
        crate::test_env::test_paths()
            .permissions_cache()
            .to_path_buf(),
    );
    if granted {
        cache.grant(
            source.to_string_lossy().into_owned(),
            vec![PermissionType::RunCommands],
        );
        cache.write_to_file().unwrap();
    }
    let site = yinz_types::web::SiteHandle::default();
    test.bridge.web = crate::web_host::WebHost::new(Some(site.clone()));
    let declaration = RunPluginOrAlias::RunPlugin(RunPlugin {
        location: RunPluginLocation::File(source),
        ..Default::default()
    });
    let mut requests = crate::web_requests::WebRequests::new(
        Some(yinz_bus::web::WebPluginParams {
            plugin: declaration,
            site,
            application: Default::default(),
        }),
        &test.bridge.web,
    );
    requests.activate(&mut test.bridge, ClientId::new(1));
    let id = test.bridge.web.target().unwrap();
    test.finish_reload(id);
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    for (instruction, _) in test.receiver::<PluginInstruction>().try_iter() {
        match instruction {
            PluginInstruction::RequestPermissions {
                plugin_id,
                instance_id,
                client_id,
                permissions,
            } => {
                test.bridge
                    .request_permissions(
                        plugin_id,
                        instance_id,
                        client_id,
                        permissions,
                        shutdown.clone(),
                    )
                    .unwrap();
            },
            PluginInstruction::PluginFailed { error, .. } => panic!("fixture load failed: {error}"),
            _ => {},
        }
    }
    test.wait_for_executor(id);
    if granted {
        assert!(
            test.bridge.web.status().unwrap().ready(),
            "{:?}",
            test.bridge.web.status()
        );
    }
    assert_eq!(test.bridge.all_plugin_ids().len(), 2);
    test.bridge.resize_plugin(id, 40, 5, shutdown).unwrap();
    test.wait_for_executor(id);
    (test, id, requests)
}

fn permission_web_send(test: &mut TestBridge, id: PluginId, client: ClientId) {
    test.bridge
        .pipe_messages(
            vec![(
                Some(id),
                Some(client),
                PipeMessage::new(
                    PipeSource::Cli(format!("permission-{client}")),
                    "permission",
                    &None,
                    &None,
                    true,
                ),
            )],
            tokio::sync::mpsc::channel(1).0,
            None,
        )
        .unwrap();
}
fn permission_web_request(test: &mut TestBridge, id: PluginId, client: ClientId) -> u64 {
    permission_web_send(test, id, client);
    permission_web_admit(test, id, client)
}
fn permission_web_admit(test: &mut TestBridge, id: PluginId, client: ClientId) -> u64 {
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    let receiver = test.receiver::<PluginInstruction>();
    loop {
        let (instruction, _) = receiver.recv_timeout(rv::default_timeout()).unwrap();
        match instruction {
            PluginInstruction::RequestPermissions {
                plugin_id,
                instance_id,
                client_id,
                permissions,
            } => {
                assert_eq!((plugin_id, client_id), (id, client));
                assert_eq!(instance_id, test.instance_id(id, client));
                test.bridge
                    .request_permissions(plugin_id, instance_id, client_id, permissions, shutdown)
                    .unwrap();
                break;
            },
            PluginInstruction::PluginFailed { error, .. } => panic!("unexpected failure: {error}"),
            _ => {},
        }
    }
    test.wait_for_executor(id);
    *test.bridge.permission_requests.keys().max().unwrap()
}

#[test]
fn web_startup_permission_peer_pending_preserves_ready_publication() {
    let (mut test, id, mut requests) = permission_web_fixture();
    let before = test.bridge.web.status().unwrap();
    permission_web_request(&mut test, id, ClientId::new(2));
    assert_eq!(test.bridge.web.status().unwrap(), before);
    requests.activate(&mut test.bridge, ClientId::new(1));
    assert_eq!(test.bridge.web.status().unwrap(), before);
    let peer = test.instance_id(id, ClientId::new(2));
    test.bridge.remove_client(ClientId::new(2));
    test.wait_for_executor(id);
    test.bridge.cancel_permission_requests(id, Some(peer));
    assert!(test.bridge.permission_requests.is_empty());
    assert_eq!(test.bridge.web.status().unwrap(), before);
    test.bridge.unload_plugin(id).unwrap();
}

#[test]
fn web_startup_permission_peer_denial_preserves_ready_publication() {
    let (mut test, id, mut requests) = permission_web_fixture();
    let before = test.bridge.web.status().unwrap();
    let token = permission_web_request(&mut test, id, ClientId::new(2));
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge
        .answer_permissions(token, PermissionStatus::Denied, None, shutdown)
        .unwrap();
    test.wait_for_executor(id);
    assert_eq!(test.bridge.web.status().unwrap(), before);
    // Both request and answer batches have completed; pulses cannot consume a retry.
    let starts = test.bridge.next_load_id;
    for _ in 0..8 {
        requests.activate(&mut test.bridge, ClientId::new(1));
        assert_eq!(
            test.bridge
                .web
                .pulse(std::time::Instant::now() + Duration::from_secs(2)),
            crate::web_startup::Action::None
        );
    }
    assert_eq!(test.bridge.next_load_id, starts);
    permission_web_completion(&mut test, id, ClientId::new(2), 1);
    test.bridge.unload_plugin(id).unwrap();
}

fn permission_web_completion(test: &mut TestBridge, id: PluginId, client: ClientId, count: usize) {
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    loop {
        test.wait_for_executor(id);
        let drawn = frames_by_client(test, id);
        if drawn
            .iter()
            .any(|(owner, f)| *owner == client && f == &format!("size answers={count}"))
        {
            break;
        }
        let (instruction, _) = test
            .receiver::<PluginInstruction>()
            .recv_timeout(rv::default_timeout())
            .unwrap();
        match instruction {
            PluginInstruction::PluginTick(plugin, _, generation) => {
                test.bridge
                    .plugin_tick(plugin, generation, shutdown.clone())
            },
            PluginInstruction::PluginFailed { error, .. } => panic!("unexpected failure: {error}"),
            _ => {},
        }
    }
}

#[test]
fn web_startup_permission_coalesced_parents_in_both_orders_and_selected_denial() {
    use yinz_types::web::{ApplicationFailure as Failure, ApplicationPhase as Phase};
    for order in [[2, 1], [1, 2]] {
        for answer in [PermissionStatus::Granted, PermissionStatus::Denied] {
            let (mut test, id, mut requests) = permission_web_fixture();
            let before = test.bridge.web.status().unwrap();
            // Queue both guest calls before admitting either host request: once admitted,
            // the coordinator intentionally caches later ordinary events for the plugin ID.
            for client in order {
                permission_web_send(&mut test, id, ClientId::new(client));
            }
            test.wait_for_executor(id);
            let mut token = 0;
            for client in order {
                token = permission_web_admit(&mut test, id, ClientId::new(client));
            }
            assert_eq!(test.bridge.permission_requests.len(), 1);
            assert_eq!(
                test.bridge.web.status().unwrap().phase,
                Phase::PermissionBlocked
            );
            let starts = test.bridge.next_load_id;
            // The request batch is drained. Active-time pulses while blocked cannot expire or
            // restart it, even beyond the production unpublished deadline.
            for _ in 0..4 {
                requests.activate(&mut test.bridge, ClientId::new(1));
                assert_eq!(
                    test.bridge
                        .web
                        .pulse(std::time::Instant::now() + Duration::from_secs(120)),
                    crate::web_startup::Action::None
                );
            }
            let (shutdown, _) = tokio::sync::mpsc::channel(1);
            test.bridge
                .answer_permissions(token, answer, None, shutdown)
                .unwrap();
            permission_web_completion(&mut test, id, ClientId::new(1), 1);
            // Ask the runtime to draw both parents after both private FIFO completions.
            test.bridge
                .resize_plugin(id, 41, 5, tokio::sync::mpsc::channel(1).0)
                .unwrap();
            permission_web_completion(&mut test, id, ClientId::new(2), 1);
            requests.activate(&mut test.bridge, ClientId::new(1));
            let status = test.bridge.web.status().unwrap();
            assert_eq!(
                (
                    status.target,
                    status.load,
                    status.generation,
                    status.attempts
                ),
                (
                    before.target,
                    before.load,
                    before.generation,
                    before.attempts
                )
            );
            if answer == PermissionStatus::Denied {
                assert_eq!(status.phase, Phase::Failed);
                assert_eq!(status.failure, Some(Failure::PermissionDenied));
                assert_eq!(status.retry_after_s, None);
            } else {
                assert!(status.ready());
            }
            assert_eq!(test.bridge.next_load_id, starts);
            for client in [1, 2] {
                let instance = test.instance_id(id, ClientId::new(client));
                let target = test
                    .bridge
                    .plugin_map
                    .lock()
                    .unwrap()
                    .permission_instance(id, instance)
                    .unwrap();
                let permissions = target.host.permissions().unwrap();
                assert!(permissions.contains(&PermissionType::RunCommands));
                assert_eq!(
                    permissions.contains(&PermissionType::ReadFiles),
                    answer == PermissionStatus::Granted
                );
            }
            test.bridge.unload_plugin(id).unwrap();
        }
    }
}

#[test]
fn web_startup_permission_distinct_peer_answer_and_cancellation_keep_selected_wait() {
    use yinz_types::web::ApplicationPhase as Phase;
    for cancel in [false, true] {
        let (mut test, id, mut requests) = permission_web_fixture();
        let selected = permission_web_request(&mut test, id, ClientId::new(1));
        let peer = test.instance_id(id, ClientId::new(2));
        let (shutdown, _) = tokio::sync::mpsc::channel(1);
        // Distinct sets cannot coalesce; this also exercises ID-wide callers that are not
        // Steel FIFO requests, without changing generic permission/cache semantics.
        test.bridge
            .request_permissions(
                id,
                peer,
                ClientId::new(2),
                vec![PermissionType::PluginData],
                shutdown.clone(),
            )
            .unwrap();
        let other = *test
            .bridge
            .permission_requests
            .keys()
            .find(|token| **token != selected)
            .unwrap();
        if cancel {
            test.bridge.remove_client(ClientId::new(2));
            test.wait_for_executor(id);
            test.bridge.cancel_permission_requests(id, Some(peer));
        } else {
            test.bridge
                .answer_permissions(other, PermissionStatus::Denied, None, shutdown.clone())
                .unwrap();
        }
        requests.activate(&mut test.bridge, ClientId::new(1));
        assert_eq!(
            test.bridge.web.status().unwrap().phase,
            Phase::PermissionBlocked
        );
        assert_eq!(test.bridge.permission_requests.len(), 1);
        assert!(test.bridge.permission_requests.contains_key(&selected));
        test.bridge
            .answer_permissions(selected, PermissionStatus::Granted, None, shutdown)
            .unwrap();
        permission_web_completion(&mut test, id, ClientId::new(1), 1);
        requests.activate(&mut test.bridge, ClientId::new(1));
        assert!(test.bridge.web.status().unwrap().ready());
        test.bridge.unload_plugin(id).unwrap();
    }
}

#[test]
fn web_startup_permission_retired_answer_cannot_change_replacement_or_stop() {
    for stop in [false, true] {
        let (mut test, id, mut requests) = permission_web_fixture();
        let token = permission_web_request(&mut test, id, ClientId::new(2));
        let old = test.bridge.web.status().unwrap();
        if stop {
            test.bridge.unload_plugin(id).unwrap();
        } else {
            test.bridge.reload_plugin_with_id(id).unwrap();
            test.finish_reload(id);
            // Cached prerequisite grants still travel through the same coordinator.
            let (shutdown, _) = tokio::sync::mpsc::channel(1);
            for (instruction, _) in test.receiver::<PluginInstruction>().try_iter() {
                if let PluginInstruction::RequestPermissions {
                    plugin_id,
                    instance_id,
                    client_id,
                    permissions,
                } = instruction
                {
                    test.bridge
                        .request_permissions(
                            plugin_id,
                            instance_id,
                            client_id,
                            permissions,
                            shutdown.clone(),
                        )
                        .unwrap();
                }
            }
            test.wait_for_executor(id);
            assert!(test.bridge.web.status().unwrap().ready());
            assert_ne!(test.bridge.web.status().unwrap().generation, old.generation);
        }
        let before = test.bridge.web.status().unwrap();
        for answer in [PermissionStatus::Denied, PermissionStatus::Granted] {
            test.bridge
                .answer_permissions(token, answer, None, tokio::sync::mpsc::channel(1).0)
                .unwrap();
            requests.activate(&mut test.bridge, ClientId::new(1));
            assert_eq!(test.bridge.web.status().unwrap(), before);
        }
        test.bridge.unload_plugin(id).unwrap();
    }
}

#[test]
fn web_startup_permission_peer_worker_uses_parent_and_cached_grant_stays_ready() {
    let (mut test, id, mut requests) = permission_web_fixture();
    let before = test.bridge.web.status().unwrap();
    test.bridge
        .post_messages_to_plugin_worker(
            id,
            ClientId::new(2),
            "probe".into(),
            vec![("request".into(), "".into())],
        )
        .unwrap();
    let token = permission_web_admit(&mut test, id, ClientId::new(2));
    assert_eq!(test.bridge.web.status().unwrap(), before);
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge
        .answer_permissions(token, PermissionStatus::Granted, None, shutdown.clone())
        .unwrap();
    let instructions = test.receiver::<PluginInstruction>();
    let worker_generation = loop {
        let (instruction, _) = instructions.recv_timeout(rv::default_timeout()).unwrap();
        match instruction {
            PluginInstruction::PluginTick(plugin, _, generation) => {
                test.bridge
                    .plugin_tick(plugin, generation, shutdown.clone())
            },
            PluginInstruction::PluginReply(_, client, generation, Event::Timer(_), _) => {
                assert_eq!(client, ClientId::new(2));
                break generation;
            },
            PluginInstruction::PluginFailed { error, .. } => panic!("worker failed: {error}"),
            _ => {},
        }
    };
    assert_ne!(Some(worker_generation), before.generation);
    // A cached parent request must still complete through the FIFO, without becoming an
    // application permission block or changing this healthy parent's previous grants.
    permission_web_send(&mut test, id, ClientId::new(2));
    test.wait_for_executor(id);
    loop {
        let (instruction, _) = instructions.recv_timeout(rv::default_timeout()).unwrap();
        if let PluginInstruction::RequestPermissions {
            plugin_id,
            instance_id,
            client_id,
            permissions,
        } = instruction
        {
            test.bridge
                .request_permissions(
                    plugin_id,
                    instance_id,
                    client_id,
                    permissions,
                    shutdown.clone(),
                )
                .unwrap();
            break;
        }
    }
    assert!(test.bridge.permission_requests.is_empty());
    permission_web_completion(&mut test, id, ClientId::new(2), 1);
    requests.activate(&mut test.bridge, ClientId::new(1));
    assert_eq!(test.bridge.web.status().unwrap(), before);
    test.bridge.unload_plugin(id).unwrap();
}

#[test]
fn web_startup_permission_selected_initializer_wait_freezes_deadline_and_grant_publishes() {
    use yinz_types::web::ApplicationPhase as Phase;
    let (mut test, id, mut requests) = permission_web_fixture_with_prerequisites(false);
    assert_eq!(
        test.bridge.web.status().unwrap().phase,
        Phase::PermissionBlocked
    );
    assert!(test.bridge.web.selected(id).is_some());
    assert_eq!(test.bridge.permission_requests.len(), 1);
    let starts = test.bridge.next_load_id;
    test.bridge.web.paused(true);
    requests.activate(&mut test.bridge, ClientId::new(1));
    test.bridge.web.paused(false);
    // Both real initializing recipients have joined. Crossing deadlines with the controlled
    // monotonic input cannot cancel their undecided permission obligation or add a load.
    assert_eq!(
        test.bridge
            .web
            .pulse(std::time::Instant::now() + Duration::from_secs(120)),
        crate::web_startup::Action::None
    );
    let token = *test.bridge.permission_requests.keys().next().unwrap();
    test.bridge
        .answer_permissions(
            token,
            PermissionStatus::Granted,
            None,
            tokio::sync::mpsc::channel(1).0,
        )
        .unwrap();
    test.wait_for_executor(id);
    requests.activate(&mut test.bridge, ClientId::new(1));
    assert!(test.bridge.web.status().unwrap().ready());
    assert_eq!(test.bridge.next_load_id, starts);
    assert_eq!(test.bridge.web.status().unwrap().attempts, 1);
    test.bridge.unload_plugin(id).unwrap();
}

#[test]
fn attachment_generation_delayed_registration_and_cleanup_preserve_live_plugin() {
    use yinz_types::render_negotiation::AttachmentGeneration;
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let a = ClientId::for_attachment(1, AttachmentGeneration([1; 16]));
    let b = ClientId::for_attachment(1, AttachmentGeneration([2; 16]));
    let c = ClientId::for_attachment(2, AttachmentGeneration([3; 16]));
    let owners = test.bridge.senders.session.clone();
    owners.register_attachment(a);
    owners.register_attachment(c);
    test.connect(&[a, c]);
    let first = test.attachment_peer(1, a, "declared");
    let initial_dir = first.plugin_own_data_dir.clone();
    test.load(first).unwrap();
    let sibling = test.attachment_peer(1, c, "declared");
    let sibling_dir = sibling.plugin_own_data_dir.clone();
    test.load(sibling).unwrap();
    let sibling_instance = test.instance_id(plugin, c);
    let gate = test.hold_executor(plugin);
    owners.register_attachment(b);
    test.bridge.add_client(b).unwrap();
    let token = test.bridge.reserve_client(b);
    test.bridge.base_modes.insert(b, InputMode::Locked);
    test.bridge.add_client(a).unwrap();
    test.bridge.remove_client(a);
    gate.send(()).unwrap();
    test.wait_for_executor(plugin);
    assert!(!test.bridge.client_is_connected(&a));
    assert!(test.bridge.client_is_connected(&b));
    assert!(Arc::ptr_eq(&test.bridge.reserve_client(b), &token));
    assert!(!token.load(Ordering::Acquire));
    assert_eq!(test.bridge.base_modes[&b], InputMode::Locked);
    assert!(!initial_dir.exists());
    assert!(sibling_dir.exists());
    assert_eq!(test.instance_id(plugin, c), sibling_instance);
    assert!(test.bridge.plugin_map.lock().unwrap().contains(plugin, b));
    test.bridge.remove_client(b);
    test.wait_for_executor(plugin);
    assert!(token.load(Ordering::Acquire));
    assert!(!test.bridge.plugin_map.lock().unwrap().contains(plugin, b));
    assert_eq!(test.instance_id(plugin, c), sibling_instance);
}

#[test]
fn attachment_generation_shared_render_starts_empty_and_keeps_deferred_prints_and_cursor() {
    use yinz_types::render_negotiation::AttachmentGeneration;
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let c = ClientId::for_attachment(2, AttachmentGeneration([3; 16]));
    let a = ClientId::for_attachment(1, AttachmentGeneration([1; 16]));
    let b = ClientId::for_attachment(1, AttachmentGeneration([2; 16]));
    let owners = test.bridge.senders.session.clone();
    owners.register_attachment(c);
    owners.register_attachment(a);
    test.connect(&[c, a]);
    let mut context = test.attachment_context(1,c,r#"
        (yinz-declare-pane)
        (define runs 0)
        (define gates (list (yinz-deferred) (yinz-deferred)))
        (define loads 0)
        (define old-done #f)
        (define (load _) (set! loads (+ loads 1)))
        (define (update event)
          (when (and (hash? event) (hash-contains? event "CustomMessage"))
            (yinz-resolve! (cadr gates) #t)) #f)
        (define (render rows cols)
          (cond ((= 2 (hash-ref (yinz-command "GetPluginIds") "client_id")) "other")
                (else
                  (set! runs (+ runs 1))
                  (cond ((= runs 1) (yinz-command (hash "ShowCursor" '(1 1))) "old")
                        ((= runs 2) (display "old-part")
                         (yinz-then (car gates) (lambda (_)
                           (display "-late") (set! old-done #t) (error "old render"))))
                        (else
                         (display "fresh")
                         (yinz-resolve! (car gates) #t)
                         (yinz-then (cadr gates) (lambda (_)
                            (unless (and old-done (= loads 1)) (error "lost old continuation or reloaded"))
                            (display "-late") (yinz-command (hash "ShowCursor" '(3 1))) "-done")))))))
    "#);
    context
        .plugin_config
        .initial_userspace_configuration
        .insert("shared", "true");
    test.load(context).unwrap();
    test.bridge.shared_plugin_ids.insert(plugin);
    let draw = |test: &TestBridge, actor, settle| {
        let (send, recv) = std::sync::mpsc::channel();
        test.bridge
            .plugin_executor
            .execute_for_plugin(plugin, move |_, map, _| {
                let running = map
                    .lock()
                    .unwrap()
                    .get_running_plugin(plugin, None)
                    .unwrap();
                let mut running = running.lock().unwrap();
                if settle {
                    running.env_mut().client_id = actor;
                    running
                        .update(&Event::CustomMessage("finish".into(), String::new()))
                        .unwrap();
                }
                send.send(render_plugin_for_clients(plugin, &mut running, &[actor]).unwrap())
                    .unwrap();
            });
        recv.recv_timeout(rv::default_timeout()).unwrap()
    };
    let cursor = |test: &TestBridge| {
        test.receiver::<ScreenInstruction>()
            .try_iter()
            .filter_map(|(msg, _)| match msg {
                ScreenInstruction::ShowPluginCursor(_, owner, position) => Some((owner, position)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let text = |assets: Vec<PluginRenderAsset>, owner| {
        assert_eq!(assets[0].client_id, c);
        assert_eq!(assets[0].bytes, b"other");
        assert_eq!(assets[1].client_id, owner);
        String::from_utf8(assets[1].bytes.clone()).unwrap()
    };
    assert_eq!(text(draw(&test, a, false), a), "old");
    assert_eq!(cursor(&test), vec![(a, Some((1, 1)))]);
    assert_eq!(text(draw(&test, a, false), a), "old");
    assert_eq!(cursor(&test), vec![(a, Some((1, 1)))]);
    owners.retire_attachment(a);
    // The retained viewport still contains "old". No asset for it may
    // be emitted, while the other live recipient keeps rendering.
    let retired = draw(&test, a, false);
    assert_eq!(retired.len(), 1);
    assert_eq!(retired[0].client_id, c);
    assert_eq!(retired[0].bytes, b"other");
    owners.register_attachment(b);
    test.bridge.add_client(b).unwrap();
    test.wait_for_executor(plugin);
    assert_eq!(text(draw(&test, b, false), b), "");
    assert!(cursor(&test).is_empty());
    let fresh = text(draw(&test, b, true), b);
    assert_eq!(fresh, "fresh-late-done");
    assert_eq!(cursor(&test), vec![(b, Some((3, 1)))]);
    // The map owner is always considered for a render, even when the
    // last viewer has left and only a watcher of its viewport remains.
    owners.retire_attachment(c);
    assert!(draw(&test, c, false).is_empty());
    let still_live = draw(&test, b, false);
    assert_eq!(still_live.len(), 1);
    assert_eq!(still_live[0].client_id, b);
    assert_eq!(still_live[0].bytes, fresh.as_bytes());
    let mut grid = yinz_terminal::panes::grid::Grid::new(
        5,
        20,
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        false,
        false,
        true,
        true,
        false,
    );
    vte::Parser::new().advance(&mut grid, fresh.as_bytes());
    assert_eq!(
        grid.as_character_lines()[0]
            .iter()
            .map(|c| c.character)
            .collect::<String>()
            .trim_end(),
        "fresh-late-done"
    );
}

fn pane_render_gate_messages(test: &TestBridge) -> Vec<bool> {
    test.receiver::<ScreenInstruction>()
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ScreenInstruction::SetPluginPaneRenderReportWanted(wanted) => Some(wanted),
            _ => None,
        })
        .collect()
}

#[test]
fn pane_render_report_gate_follows_subscribers_and_forgets_history_on_close() {
    use yinz_types::{data::PaneId, internal_ids::TerminalId};

    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let client = ClientId::new(1);
    let pane = PaneId::Terminal(TerminalId::new(1));
    let (shutdown, _receiver) = tokio::sync::mpsc::channel(1);

    assert!(!test.bridge.sync_pane_render_report_gate());
    assert_eq!(
        pane_render_gate_messages(&test),
        Vec::<bool>::new(),
        "the screen starts with the gate closed, so nothing is said"
    );

    let context = test.peer_context(1, client.get(), "reports");
    test.load(context).unwrap();
    assert!(test.bridge.sync_pane_render_report_gate());
    assert!(test.bridge.sync_pane_render_report_gate());
    assert_eq!(
        pane_render_gate_messages(&test),
        [true],
        "the screen is told once"
    );

    let mut report = PaneRenderReport::default();
    report.add_pane_contents(
        &[client],
        pane,
        PaneContents {
            viewport: vec!["kept".into()],
            ..Default::default()
        },
    );
    test.bridge
        .handle_pane_render_report(report.clone(), shutdown.clone())
        .unwrap();
    assert_eq!(
        test.bridge.previous_pane_render_report.as_ref(),
        Some(&report)
    );

    // An unsubscribe does not tell the plugin thread; the next sync notices.
    let (_, subscriptions) = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin_and_subscriptions(plugin, client)
        .unwrap();
    subscriptions
        .lock()
        .unwrap()
        .remove(&EventType::PaneRenderReport);
    assert!(!test.bridge.sync_pane_render_report_gate());
    assert_eq!(pane_render_gate_messages(&test), [false]);
    assert_eq!(
        test.bridge.previous_pane_render_report, None,
        "closing forgets the history, so the next subscriber's first report is complete"
    );
    assert_eq!(
        test.bridge
            .get_changed_panes_per_client(&report.all_pane_contents, None),
        report.all_pane_contents,
    );
    test.bridge.unload_plugin(plugin).unwrap();
}

/// Pass the request owned by a real, opened strider pane to a host callback
/// fixture while its loader is held on the executor.
pub(crate) fn with_open_picker(
    cwd: PathBuf,
    command: yinz_types::pick::PickCommand,
    check: impl FnOnce(yinz_types::pick::PickRequest),
) {
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    let caller = PluginId::new(99);
    let context = test.peer_context(99, 1, "idle");
    test.load(context).unwrap();
    let instance = test.instance_id(caller, client);
    let finder = test.bridge.next_plugin_id();
    test.bridge.plugin_executor.register_plugin(finder);
    let release = test.hold_executor(finder);
    test.bridge
        .pick_command(caller, instance, Some(1), client, cwd, command)
        .unwrap();
    assert_eq!(
        test.bridge.panes.lock().unwrap().surface(finder),
        Some(Surface::Pane)
    );
    let pending = &test.bridge.picks[&finder];
    assert_eq!(pending.pane, Some(PaneId::Plugin(finder)));
    let request = pending.request.clone();
    test.bridge
        .pick_command(
            caller,
            instance,
            Some(1),
            client,
            PathBuf::new(),
            yinz_types::pick::PickCommand::Cancel {
                request_id: "one".into(),
                timeout: false,
            },
        )
        .unwrap();
    release.send(()).unwrap();
    test.settle(finder);
    check(request);
}

fn probe_client() -> ClientId {
    ClientId::for_attachment(
        2,
        yinz_types::render_negotiation::AttachmentGeneration([13; 16]),
    )
}
#[test]
fn reply_verification_bridge_both_faults() {
    for f in rv::BOTH {
        let mut test = TestBridge::new();
        let w = test.witness();
        let client = probe_client();
        test.connect(&[client]);
        let id = PluginId::new(7);
        let context = test.attachment_context(
            7,
            client,
            r#"
(yinz-declare-pane)
(define (load config)
 (define ids (yinz-command "GetPluginIds"))
 (when (and (= (hash-ref ids "plugin_id") 7) (= (hash-ref ids "client_id") 2))
  (yinz-command (hash "SetSelectable" #f))))"#,
        );
        w.inject(f, Cmd::GetPluginIds, |o| o.at("Load"));
        test.load(context).unwrap();
        test.wait_for_executor(id);
        let instance = test.instance_id(id, client);
        let effects = test.receiver::<ScreenInstruction>().try_iter().filter(|(i, _)| {
            matches!(i, ScreenInstruction::SetSelectable(PaneId::Plugin(p), false) if *p == id)
        }).count();
        assert_eq!(effects, 1);
        let panic =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(test))).unwrap_err();
        let r = w.snapshot();
        r.completed();
        let o = r.fault(f, panic);
        assert_eq!(
            (o.site().plugin, o.site().instance, o.site().actor, o.thread),
            (id, instance, client, r.id("slot:0"))
        );
        r.id("disposer");
    }
}

#[test]
fn implicit_bridge_drop_collects_held_named_worker_after_mismatch() {
    let mut test = TestBridge::new();
    let w = test.witness();
    let client = probe_client();
    test.connect(&[client]);
    let id = PluginId::new(8);
    let context = test.attachment_context(
        8,
        client,
        r#"
(yinz-register-workers (hash "probe" (lambda (name payload)
 (define ids (yinz-command "GetPluginIds"))
 (when (and (= (hash-ref ids "plugin_id") 8) (= (hash-ref ids "client_id") 2))
   (yinz-post-plugin "verified" "bridge")))))
(define (load config) (yinz-post-worker "probe" "start" ""))"#,
    );
    w.inject(rv::Fault::Model, Cmd::GetPluginIds, |o| {
        o.at("Job") && o.role == "worker:probe"
    });
    test.load(context).unwrap();
    test.wait_for_executor(id);
    let prior = test.owner().wait(|r| r.first.is_some() && r.has("idle"));
    let worker = prior.id("worker:probe");
    let slot = prior.id("slot:0");
    let disposer = prior.id("disposer");
    let o = prior.one(Cmd::GetPluginIds, "Job");
    assert_eq!(o.thread, worker);
    let (parent, instance, workers) = {
        let p = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(id, Some(client))
            .unwrap();
        let p = p.lock().unwrap();
        (
            p.generation().unwrap(),
            p.instance_id,
            p.env().workers.as_ref().unwrap().generations().unwrap(),
        )
    };
    assert_eq!(
        (
            o.site().plugin,
            o.site().actor,
            o.site().instance,
            o.site().parent
        ),
        (id, client, instance, Some(parent))
    );
    assert_eq!(workers, [o.site().generation.unwrap()]);
    let markers = test
        .receiver::<PluginInstruction>()
        .try_iter()
        .filter(|(i, _)| {
            matches!(i, PluginInstruction::PluginReply(p,c,g,Event::CustomMessage(n,b),_)
            if (*p,*c,*g) == (id,client,parent) && n == "verified" && b == "bridge")
        })
        .count();
    assert_eq!(markers, 1);
    test.collection.after_slot = Some(slot);
    w.hold_worker("probe", test.owner().hold(worker, None));
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _fixture = test;
    }))
    .unwrap_err();
    let r = w.snapshot();
    r.held(worker);
    assert_eq!(r.first, prior.first);
    assert_eq!(r.fault(rv::Fault::Model, panic), o);
    assert_eq!(r.finished, Some(std::thread::current().id()));
    assert!(r.disconnected);
    assert_ne!(slot, disposer);
    assert_ne!(disposer, std::thread::current().id());
    assert!(r.marked(disposer, "sole map") && r.marked(disposer, "map dropped"));
    assert!(r.marked(worker, "cancelled") && r.marked(worker, "worker returned"));
    assert!(r
        .events
        .iter()
        .any(|e| matches!(e,rv::Event::Started(t,by) if *t==worker && *by==disposer)));
    assert!(r
        .events
        .iter()
        .any(|e| matches!(e,rv::Event::Send(t,"worker exit",true) if *t==worker)));
    for t in [slot, disposer, worker] {
        assert_eq!(r.joined(t), Some(true))
    }
    assert_eq!(r.errors.len(), 1);
}

#[test]
fn owned_cli_pipe_records_command_output_and_unblock() {
    let mut test = TestBridge::new();
    let client = probe_client();
    test.connect(&[client]);
    let plugin = PluginId::new(41);
    let context = test.attachment_peer(41, client, "owned");
    test.load(context).unwrap();
    let instance = test.instance_id(plugin, client);
    let w = test.witness();
    w.watch(&[
        Cmd::GetPluginIds,
        Cmd::CliPipeOutput,
        Cmd::UnblockCliPipeInput,
    ]);
    let stream = "owned-probe";
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge
        .pipe_messages(
            vec![(
                Some(plugin),
                Some(client),
                PipeMessage::new(
                    PipeSource::Cli(stream.into()),
                    "probe",
                    &Some("73591".into()),
                    &None,
                    true,
                ),
            )],
            shutdown,
            None,
        )
        .unwrap();
    test.wait_for_executor(plugin);
    let outputs: Vec<_> = test
        .receiver::<ServerInstruction>()
        .try_iter()
        .filter_map(|(i, _)| match i {
            ServerInstruction::CliPipeOutput(s, text) if s == stream => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(outputs, ["73591"]);
    let prior = test.owner().wait(|r| r.checked.len() >= 3);
    drop(test);
    let end = w.snapshot();
    end.clean();
    for r in [&prior, &end] {
        assert_eq!(r.checked.len(), 3);
        for (check, kind) in r.checked.iter().zip([
            Cmd::GetPluginIds,
            Cmd::CliPipeOutput,
            Cmd::UnblockCliPipeInput,
        ]) {
            let o = r.verify(check);
            assert_eq!(o.command, kind);
            assert_eq!(o.callbacks, ["Pipe"]);
            assert_eq!(
                (o.site().plugin, o.site().instance, o.site().actor, o.thread),
                (plugin, instance, client, r.id("slot:0"))
            );
        }
    }
}

#[test]
fn actor_call_pane_budget() {
    let limit = 96 * 1024 * 1024;
    assert_eq!(54 + 6 * 16_777_207, limit);
    assert!(26 + 6 * 16_777_207 + 1 < limit);
    for pane in [true, false] {
        for owned_steel in [false, true] {
            check_configuration(pane, 3, owned_steel);
        }
    }
}

fn check_prior_configuration(pane: bool) {
    // The exact-fit Describe needs the extension negotiated with xtask's retained worker.
    check_configuration(pane, 16_777_207, true);
}

fn check_configuration(pane: bool, escapes: usize, owned_steel: bool) {
    let mut test = TestBridge::new();
    let id = PluginId::new(392);
    let client = ClientId::new(1);
    test.connect(&[client]);
    let declaration = if pane { "(yinz-declare-pane)" } else { "" };
    let source = format!(
        r#"
        {declaration}
        (define checked #f)
        (define original yinz-pane-declared?)
        (define (verify config)
          (unless (and (equal? (hash-keys->list config) (list "x"))
                       (equal? (hash-ref config "x") (make-string {escapes} (integer->char 27))))
            (error "configuration changed")))
        (set! yinz-pane-declared? (lambda (config)
          (verify config)
          (set! checked #t)
          (original config)))
        (define (load config)
          (unless (and checked %yinz-pane-sealed) (error "missing declaration check"))
          (verify config)
          (yinz-command (hash "Subscribe" '("CustomMessage")))
          (void))
        (define (render rows cols) "intact")"#
    );
    let mut context = test.context(392, 1, &source);
    context.owned_steel = owned_steel;
    // The original pane Invoke spends 46 bytes on its envelope at exactly 96 MiB.
    let configuration =
        PluginUserConfiguration::new(BTreeMap::from([("x".into(), "\u{1b}".repeat(escapes))]));
    let scanned = yinz_steel::manifest::pane_declaration(&source)
        .unwrap()
        .applies(configuration.inner());
    assert_eq!(scanned, pane);
    assert_eq!(test.bridge.panes.lock().unwrap().scanned(id), Some(scanned));
    context.plugin_config.initial_userspace_configuration = configuration;
    test.load(context).unwrap();
    let instance = test.instance_id(id, client);
    let instructions: Vec<_> = test
        .receiver::<PluginInstruction>()
        .try_iter()
        .map(|(i, _)| i)
        .collect();
    assert!(instructions.iter().any(|i| matches!(i, PluginInstruction::PluginSubscribedToEvents(plugin, owner, events, _, token, ..)
        if (*plugin,*owner,*token)==(id,client,instance) && events.contains(&EventType::CustomMessage))));
    let generation = instructions
        .iter()
        .find_map(|i| match i {
            PluginInstruction::PluginTick(plugin, owner, generation)
                if (*plugin, *owner) == (id, client) =>
            {
                Some(*generation)
            },
            _ => None,
        })
        .expect("scheduled initial tick");
    let (tx, rx) = std::sync::mpsc::channel();
    test.bridge
        .plugin_executor
        .execute_for_plugin(id, move |_, map, _| {
            let running = map
                .lock()
                .unwrap()
                .get_running_plugin(id, Some(client))
                .unwrap();
            let mut running = running.lock().unwrap();
            assert_eq!(running.instance_id, instance);
            assert_eq!(running.generation(), Some(generation));
            assert!(!running.is_unavailable());
            assert_eq!(running.has_area(), pane);
            assert_eq!(
                running.env().surface,
                if pane {
                    Surface::Pane
                } else {
                    Surface::Headless
                }
            );
            assert_eq!(running.plugin_tick().unwrap(), pane);
            assert!(!running.plugin_tick().unwrap());
            if pane {
                assert_eq!(running.render(5, 20).unwrap(), b"intact");
            }
            tx.send(()).unwrap();
        });
    rx.recv_timeout(yinz_test_support::default_timeout())
        .unwrap();
    test.bridge.unload_plugin(id).unwrap();
}

#[test]
fn pane_load_preserves_prior_configuration() {
    check_prior_configuration(true);
}

#[test]
fn headless_load_preserves_prior_configuration() {
    check_prior_configuration(false);
}

#[test]
fn typed_deferred_load_publishes_only_after_successful_delivery() {
    use yinz_types::web::{ApplicationPhase, SiteHandle};
    for success in [true, false] {
        let mut test = TestBridge::new();
        let client = ClientId::new(1);
        test.connect(&[client]);
        let plugin = custom_web_plugin(
            &test,
            r#"
            (define gate (yinz-deferred))
            (define (load config)
              (request-grants)
              (yinz-command (hash "HttpPublish" (hash "path" "/" "content_type" "text/plain; charset=utf-8" "body" "partial")))
              gate)
            (define (pipe message)
              (if (equal? (hash-ref message "name") "resolve")
                  (yinz-resolve! gate #t)
                  (yinz-reject! gate "load rejected"))
              #f)"#,
        );
        let site = SiteHandle::default();
        test.bridge.web = crate::web_host::WebHost::new(Some(site.clone()));
        let mut requests = crate::web_requests::WebRequests::new(
            Some(yinz_bus::web::WebPluginParams {
                plugin,
                site: site.clone(),
                application: Default::default(),
            }),
            &test.bridge.web,
        );
        requests.activate(&mut test.bridge, client);
        let id = test.bridge.web.target().unwrap();
        test.finish_reload(id);
        let generation = test.bridge.web.selected(id).unwrap();
        let current = site.current().unwrap();
        assert_eq!(
            (current.plugin_id, current.generation),
            (Some(id), generation)
        );
        assert_eq!(current.pages["/"].bytes.as_ref(), b"partial");
        let before = test.bridge.web.status().unwrap();
        assert_eq!(before.phase, ApplicationPhase::Loading);
        assert_eq!(before.generation, Some(generation));
        test.pipe(id, if success { "resolve" } else { "reject" });
        test.wait_for_executor(id);
        let after = test.bridge.web.status().unwrap();
        assert_eq!(after.ready(), success);
        assert_eq!(
            (after.target, after.load, after.attempts),
            (Some(id), before.load, 1)
        );
        if success {
            assert_eq!(after.generation, Some(generation));
            assert_eq!(test.bridge.web.selected(id), Some(generation));
        } else {
            assert!(test
                .receiver::<PluginInstruction>()
                .try_iter()
                .any(|(i, _)| matches!(i,
                PluginInstruction::PluginFailed { plugin_id, generation:Some(g), error, .. }
                if plugin_id == id && g == generation && error.contains("load rejected"))));
        }
        test.bridge.unload_plugin(id).unwrap();
    }
}

#[test]
fn typed_worker_ops_name_limits() {
    use crate::background_worker::tests::Observations;
    use crate::plugin_process::PluginProcess;
    let names = (0..16)
        .map(|i| match i {
            0 => "a".into(),
            1 => "é".repeat(64),
            _ => format!("worker-{i}"),
        })
        .collect::<Vec<_>>();
    let source = |names: &[String]| {
        format!(
            r#"
        (set! yinz-worker-names (lambda () (list {})))
        (define (load config) (yinz-command (hash "Subscribe" (list "CustomMessage"))))"#,
            names
                .iter()
                .map(|name| format!("{name:?}"))
                .collect::<Vec<_>>()
                .join(" ")
        )
    };
    let mut env = crate::test_env::test_env();
    let dir = tempdir().unwrap();
    let path = dir.path().join("list.scm");
    let valid = source(&names);
    std::fs::write(&path, &valid).unwrap();
    env.plugin_config.path = path.clone();
    let mut steel = PluginProcess::new(&valid, &path, env, Default::default()).unwrap();
    assert_eq!(steel.worker_names().unwrap(), names);
    drop(steel);

    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    let mut too_many = names;
    too_many.push("extra".into());
    for (index, list) in [
        too_many,
        vec!["ok".into(), String::new()],
        vec!["ok".into(), "x".repeat(129)],
        vec!["ok".into(), format!("{}x", "é".repeat(64))],
    ]
    .into_iter()
    .enumerate()
    {
        let context = test.context(393 + index as u32, 1, &source(&list));
        let id = context.plugin_id;
        let path = context.plugin_config.path.clone();
        let observations = Observations::new(&path);
        let error = test.load(context).unwrap_err();
        let reason = "a Steel plugin supports up to 16 workers with names of 1–128 bytes";
        assert_eq!(
            format!("{error:#}"),
            format!(
                "failed to start the script plugin at '{}': {reason}",
                path.display()
            )
        );
        observations.no_more();
        assert!(test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(id, None)
            .is_none());
        assert!(!test
            .receiver::<PluginInstruction>()
            .try_iter()
            .any(|(i, _)| matches!(
                i,
                PluginInstruction::PluginSubscribedToEvents(..) | PluginInstruction::PluginTick(..)
            )));
        let (tx, rx) = std::sync::mpsc::channel();
        test.bridge
            .plugin_executor
            .execute_for_plugin(id, move |_, _, _| {
                tx.send(crate::plugin_process::runtime_count()).unwrap()
            });
        assert_eq!(rx.recv_timeout(rv::default_timeout()).unwrap(), 0);
    }
    let context = test.context(
        400,
        1,
        r#"(yinz-register-workers (hash "ok" (lambda (a b) #f))) (define (load c) (void))"#,
    );
    let observations = Observations::new(&context.plugin_config.path);
    test.load(context).unwrap();
    observations.spawned();
    drop(observations);
    test.bridge.unload_plugin(PluginId::new(400)).unwrap();
}

#[test]
fn describe_shape_precedes_roster_limits() {
    use crate::background_worker::tests::Observations;
    use crate::plugin_process::describe_observation::{observe, Event as Report};
    let _owner = rv::direct().expect("direct owner");
    let dir = tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("roster.scm");
    let before = crate::plugin_process::runtime_count();
    for (body, valid) in [
        (r#"'("z" "é" "a" "é" "z")"#, true),
        (r#"(list "" #f)"#, false),
        (
            r#"(append (map (lambda (i) "x") (range 17)) (list #f))"#,
            false,
        ),
    ] {
        let source = format!("(set! yinz-worker-names (lambda () {body}))");
        std::fs::write(&path, &source).unwrap();
        let mut env = crate::test_env::test_env();
        env.plugin_config.path = path.clone();
        env.plugin_config.location = RunPluginLocation::File(path.clone());
        let client = env.client_id;
        let spawns = Observations::new(&path);
        let (sent, received) = std::sync::mpsc::channel();
        let _guard = observe(&path, move |c, g, active, event| {
            if matches!(
                event,
                Report::Names | Report::Describe(_) | Report::Invoke(_)
            ) {
                sent.send((c, g, active, event)).unwrap();
            }
        });
        let mut plugin =
            crate::plugin_process::PluginProcess::new(&source, &path, env, Default::default())
                .unwrap();
        let generation = plugin.generation();
        let result = plugin.worker_names();
        if valid {
            assert_eq!(result.unwrap(), ["z", "é", "a", "é", "z"]);
        } else {
            let error = result.unwrap_err();
            assert_eq!(error.to_string(), "reading Steel worker names");
            assert_eq!(
                error
                    .downcast_ref::<serde_json::Error>()
                    .unwrap()
                    .to_string(),
                "invalid type: boolean \x60false\x60, expected a string"
            );
        }
        plugin.dispose_with_cleanup(false);
        assert_eq!(
            received.try_iter().collect::<Vec<_>>(),
            [(client, generation, true, Report::Names)]
        );
        assert_eq!(crate::plugin_process::runtime_count(), before);
        spawns.no_more();
    }
}

fn strict_peer(test: &TestBridge, context: &mut LoadingContext, caps: &str) -> std::path::PathBuf {
    let dir = test._dirs[0].path().canonicalize().unwrap();
    let path = dir.join("v1_peer.py");
    std::fs::write(&path, include_str!("v1_peer.py")).unwrap();
    let script = dir.join("v1_peer");
    yinz_test_support::write_warm_script(&script, &format!(r#"exec python3 -I -B "$0.py" {caps}"#));
    context.strict_peer = Some(script);
    path.with_extension("log")
}

fn wire_ops(log: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .filter_map(|line| {
            let m: serde_json::Value = serde_json::from_str(line).unwrap();
            let op = &m.get("Call")?["operation"];
            Some(
                op.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| op.as_object().unwrap().keys().next().unwrap().clone()),
            )
        })
        .collect()
}

#[test]
fn v1_render_assets_distinguish_unchanged_empty_and_tick() {
    use yinz_types::internal_ids::AttachmentGeneration;
    let mut test = TestBridge::new();
    let plugin = PluginId::new(1);
    let a = ClientId::for_attachment(1, AttachmentGeneration([1; 16]));
    let b = ClientId::for_attachment(2, AttachmentGeneration([2; 16]));
    test.bridge.senders.session.register_attachment(a);
    test.bridge.senders.session.register_attachment(b);
    test.connect(&[a, b]);
    let mut context = test.attachment_context(1, a, "(yinz-declare-pane)");
    context
        .plugin_config
        .initial_userspace_configuration
        .insert("shared", "true");
    let log = strict_peer(&test, &mut context, "render");
    test.load(context).unwrap();
    test.bridge.shared_plugin_ids.insert(plugin);
    let draw = || {
        let (tx, rx) = std::sync::mpsc::channel();
        test.bridge
            .plugin_executor
            .execute_for_plugin(plugin, move |_, map, _| {
                let instance = map
                    .lock()
                    .unwrap()
                    .get_running_plugin(plugin, None)
                    .unwrap();
                let mut p = instance.lock().unwrap();
                tx.send((
                    p.generation().unwrap(),
                    render_plugin_for_clients(plugin, &mut p, &[a, b]).unwrap(),
                ))
                .unwrap();
            });
        rx.recv_timeout(rv::default_timeout()).unwrap()
    };
    let (g, old) = draw();
    assert_eq!(old.len(), 2);
    assert_eq!(old[0].bytes, b"prior A");
    assert_eq!(old[1].bytes, b"prior B");
    let (_, assets) = draw();
    assert_eq!(assets.len(), 1);
    assert_eq!(assets[0].plugin_id, plugin);
    assert_eq!(assets[0].client_id, b);
    assert!(assets[0].bytes.is_empty());
    let screen = test.receiver::<ScreenInstruction>();
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge.plugin_tick(plugin, g + 1, shutdown.clone());
    test.settle(plugin);
    assert!(!screen
        .try_iter()
        .any(|(msg, _)| matches!(msg, ScreenInstruction::PluginBytes(_))));
    test.bridge.plugin_tick(plugin, g, shutdown);
    test.settle(plugin);
    let output: Vec<_> = screen
        .try_iter()
        .filter_map(|(msg, _)| {
            if let ScreenInstruction::PluginBytes(bytes) = msg {
                Some(bytes)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(output.len(), 1);
    assert_eq!(output[0].len(), 1);
    assert_eq!(output[0][0].plugin_id, plugin);
    assert_eq!(output[0][0].client_id, a);
    assert_eq!(output[0][0].bytes, b"settled\n\rA");
    let ops = wire_ops(&log);
    assert!(
        ops.ends_with(
            &["Render", "Render", "Render", "Render", "Tick", "Render", "Render"].map(String::from)
        ),
        "{ops:?}"
    );
}

#[test]
fn v1_cached_pipe_refusal_and_instance_completion() {
    let mut test = TestBridge::new();
    let client = probe_client();
    test.connect(&[client]);
    let plugin = PluginId::new(41);
    let mut context = test.attachment_context(41, client, "(void)");
    let run = RunPlugin {
        location: context.plugin_config.location.clone(),
        ..Default::default()
    };
    let log = strict_peer(&test, &mut context, "");
    test.bridge.loading_plugins.insert((plugin, run));
    test.bridge.cache_plugin_events(plugin);
    test.pipe(plugin, "A");
    test.pipe(plugin, "B");
    assert!(test.bridge.pending_pipes.has_recipient(plugin));
    test.load(context).unwrap();
    let before = wire_ops(&log);
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge
        .apply_cached_events_and_resizes_for_plugin(plugin, shutdown)
        .unwrap();
    test.settle(plugin);
    let mut failures = test.pipe_failures();
    failures.sort();
    assert_eq!(failures, ["A", "B"]);
    assert!(!test.bridge.pending_pipes.has_recipient(plugin));
    assert_eq!(wire_ops(&log), before);
}

#[test]
fn v1_pipe_refusal_never_reaches_the_runner() {
    let mut test = TestBridge::new();
    let mut ctx = test.context(43, 1, "(void)");
    let plugin = ctx.plugin_id;
    let log = strict_peer(&test, &mut ctx, "");
    test.load(ctx).unwrap();
    let before = wire_ops(&log);
    for name in ["first", "second"] {
        test.pipe(plugin, name);
        test.settle(plugin);
        assert_eq!(test.pipe_failures(), [name]);
        assert!(!test.bridge.pending_pipes.has_recipient(plugin));
    }
    assert_eq!(wire_ops(&log), before);
}

#[test]
fn v1_stable_worker_names_and_routing() {
    let mut test = TestBridge::new();
    let context = test.context(
        62,
        1,
        r#"
        (yinz-register-workers (hash "first" (lambda (n p) #f) "second" (lambda (n p) #f)))
        (set! yinz-worker-names (lambda () '("first" "second" "first")))"#,
    );
    let id = context.plugin_id;
    test.load(context).unwrap();
    let running = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, None)
        .unwrap();
    let workers = running.lock().unwrap().env().workers.clone().unwrap();
    let gens = workers.generations().unwrap();
    assert_eq!(gens.len(), 2);
    assert_ne!(gens[0], gens[1]);
    for name in ["first", "second"] {
        workers
            .post(name, ClientId::new(1), "job".into(), "payload".into())
            .unwrap();
    }
    assert!(workers
        .post("third", ClientId::new(1), "job".into(), String::new())
        .is_err());
    test.bridge.unload_plugin(id).unwrap();
    drop(running);
    drop(test);
    assert!(workers.generations().unwrap().is_empty());
}

#[test]
fn v1_palette_capability_registration_and_delivery() {
    use yinz_types::command_palette::{Command, Message};
    use yinz_types::data::{PermissionType, PluginCommand};
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    let mut context = test.context(63, 1, "(void)");
    let id = context.plugin_id;
    let log = strict_peer(&test, &mut context, "");
    test.load(context).unwrap();
    let running = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, None)
        .unwrap();
    let mut instance = running.lock().unwrap();
    let generation = instance.generation().unwrap();
    *instance.env().permissions.lock().unwrap() =
        Some(HashSet::from([PermissionType::ReadApplicationState]));
    let register = PluginCommand::CommandPalette(Command::Register {
        id: "action".into(),
        title: "Action".into(),
        registration: "test".into(),
        static_actions: true,
    });
    let result = crate::yinz_exports::run_plugin_command(instance.env_mut(), register);
    assert!(format!("{:#}", result.err().unwrap()).contains("capability palette"));
    drop(instance);
    let before = wire_ops(&log);
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge.plugin_palette(
        yinz_bus::command_palette::Delivery {
            owner: yinz_bus::command_palette::Owner {
                plugin_id: id,
                generation,
                client_id: Some(client),
            },
            client,
            message: Message::Disconnect,
            active: None,
        },
        shutdown,
    );
    test.settle(id);
    assert_eq!(wire_ops(&log), before);
    assert!(!running.lock().unwrap().is_disposed());
}

#[test]
fn v1_web_capability_publication_delivery_and_pending() {
    use yinz_types::data::{PermissionType, PluginCommand};
    let mut test = TestBridge::new();
    let id = PluginId::new(64);
    test.bridge.web = crate::web_host::WebHost::new(Some(Default::default()));
    test.bridge.web.set_target(Some(id));
    test.connect(&[ClientId::new(1)]);
    let mut context = test.context(64, 1, "(void)");
    let log = strict_peer(&test, &mut context, "");
    test.load(context).unwrap();
    let running = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, None)
        .unwrap();
    let mut instance = running.lock().unwrap();
    let generation = instance.generation().unwrap();
    assert_eq!(test.bridge.web.selected(id), None);
    *instance.env().permissions.lock().unwrap() =
        Some(HashSet::from([PermissionType::RunCommands]));
    let publish = PluginCommand::HttpAssets {
        prefix: "/".into(),
        directory: "static".into(),
    };
    let result = crate::yinz_exports::run_plugin_command(instance.env_mut(), publish);
    assert!(format!("{:#}", result.err().unwrap()).contains("capability web"));
    drop(instance);
    let before = wire_ops(&log);
    let (_, mut rx) = web_transport_request(&test, id, generation, 1, "/api/test");
    test.settle(id);
    assert!(matches!(
        rx.try_recv().unwrap(),
        yinz_types::web::WebReply::Unavailable { .. }
    ));
    assert_eq!(wire_ops(&log), before);
    assert!(running
        .lock()
        .unwrap()
        .env()
        .web_pending
        .lock()
        .unwrap()
        .is_empty());
}

#[test]
fn detached_layout_import_delivers_input_to_shared_subscriber() {
    for cached in [false, true] {
        let mut test = TestBridge::new();
        test.witness().watch(&[Cmd::GetPluginIds]);
        let id = PluginId::new(1);
        let owner = ClientId::for_attachment(
            1,
            yinz_types::render_negotiation::AttachmentGeneration([1; 16]),
        );
        test.connect(&[owner]);
        let session = test.bridge.senders.session.clone();
        session.register_attachment(owner);
        let mut context = test.attachment_peer(id.get(), owner, "layout-import");
        context
            .plugin_config
            .initial_userspace_configuration
            .insert("shared", "true");
        test.load(context).unwrap();
        test.bridge.shared_plugin_ids.insert(id);
        let running = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(id, Some(owner))
            .unwrap();

        let (shutdown, _shutdown_rx) = tokio::sync::mpsc::channel(1);
        let terminal_input = vec![(None, Some(owner), Event::InputReceived)];
        test.bridge
            .update_plugins(terminal_input.clone(), shutdown.clone())
            .unwrap();
        test.settle(id);
        assert_eq!(test.owner().snapshot().checked.len(), 1);

        let release = test.hold_executor(id);
        test.bridge
            .update_plugins(terminal_input, shutdown.clone())
            .unwrap();
        session.retire_attachment(owner);
        test.bridge.remove_client(owner);
        release.send(()).unwrap();
        test.settle(id);
        assert!(!session.owns_attachment(owner));
        assert_eq!(test.owner().snapshot().checked.len(), 1);

        test.bridge
            .update_plugins(
                vec![(
                    Some(id),
                    Some(owner),
                    Event::CustomMessage("import".into(), String::new()),
                )],
                shutdown.clone(),
            )
            .unwrap();
        let screen = test.receiver::<ScreenInstruction>();
        let deadline = Instant::now() + rv::default_timeout();
        loop {
            let (instruction, _) = screen
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if let ScreenInstruction::OpenInitialTabs {
                tabs, client_id, ..
            } = instruction
            {
                assert_eq!(client_id, owner);
                assert_eq!(tabs.len(), 2);
                for (mut tab, id) in tabs.into_iter().zip([27, 12]) {
                    tab.completion
                        .as_mut()
                        .unwrap()
                        .set_affected_tab_id(TabId::new(id));
                }
                break;
            }
        }
        test.settle(id);
        assert!(!running.lock().unwrap().is_unavailable());
        if cached {
            test.bridge.cache_plugin_events(id);
        }
        let instructions = test.receiver::<PluginInstruction>();
        let actors: Vec<_> = instructions
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PluginInstruction::LayoutImportInput(actor) => Some(actor),
                _ => None,
            })
            .collect();
        assert_eq!(actors, [owner]);
        test.bridge
            .layout_import_input(owner, shutdown.clone())
            .unwrap();
        if cached {
            test.bridge
                .apply_cached_events(vec![id], true, shutdown)
                .unwrap();
        }
        test.settle(id);
        let report = test.owner().snapshot();
        assert_eq!(report.checked.len(), 2, "cached={cached}: {report:?}");
        assert_eq!(report.checked[1].origin.site().actor, owner);
    }
}

#[test]
fn live_cached_claim_order() {
    for cached in [false, true] {
        let mut test = TestBridge::new();
        test.witness().watch(&[Cmd::GetPluginIds]);
        let id = PluginId::new(1);
        let client = ClientId::new(1);
        let context = test.peer_context(1, 1, "claims");
        test.load(context).unwrap();
        let plugin = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(id, Some(client))
            .unwrap();
        let generation = plugin.lock().unwrap().generation().unwrap();
        let (shutdown, _) = tokio::sync::mpsc::channel(1);
        if cached {
            test.bridge
                .cached_events_for_pending_plugins
                .insert(id, vec![]);
        }
        let mut ids = vec![];
        let events = [
            Event::Timer(yinz_types::units::FractionalSeconds::new(1.)),
            Event::InputReceived,
            Event::CustomMessage("ok".into(), "".into()),
        ]
        .into_iter()
        .map(|event| {
            let reply = crate::test_env::queued(generation, client, event.clone());
            ids.push(reply);
            (client, event, Some(reply))
        })
        .collect();
        let pending = crate::test_env::queued(generation, client, Event::InputReceived);
        test.bridge
            .plugin_replies(id, generation, events, shutdown.clone())
            .unwrap();
        if cached {
            test.bridge
                .apply_cached_events(vec![id], false, shutdown)
                .unwrap();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        test.bridge
            .plugin_executor
            .execute_for_plugin(id, move |_, _, _| {
                tx.send(ids.into_iter().all(|i| i.claim().is_none()) && pending.claim().is_some())
                    .unwrap();
            });
        assert!(rx.recv_timeout(rv::default_timeout()).unwrap());
        assert!(!plugin.lock().unwrap().is_unavailable());
        let report = test.owner().snapshot();
        assert_eq!(
            report
                .checked
                .iter()
                .filter(|c| c.origin.command == Cmd::GetPluginIds)
                .count(),
            1,
            "{report:?}"
        );
    }
}

#[test]
fn foreign_drop_disposes_only_retired_generation() {
    use crate::{
        plugin_process::{generations, PluginProcess},
        test_env::{notification, queued, test_env},
    };
    let test = TestBridge::new();
    let id = PluginId::new(1);
    let client = ClientId::new(1);
    let executor = &test.bridge.plugin_executor;
    executor.register_plugin(id);
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    assert!(executor.execute_for_plugin_tagged(
        id,
        "two generations",
        false,
        move |senders, _, _| {
            let baseline = generations();
            let make = |source| {
                let mut env = test_env();
                env.senders = senders.clone();
                let mut p = PluginProcess::new(
                    source,
                    std::path::Path::new("instance.scm"),
                    env,
                    Arc::default(),
                )
                .unwrap();
                p.load(&Default::default(), true).unwrap();
                p
            };
            let old = make(r#"(define (render r c) "old")"#);
            let new = make(r#"(define (render r c) "survivor")"#);
            let mut both = baseline.clone();
            assert!(both.insert(old.generation()));
            assert!(both.insert(new.generation()));
            assert_eq!(generations(), both);
            for g in [old.generation(), new.generation()] {
                assert!(queued(g, client, Event::InputReceived).claim().is_some());
            }
            tx.send((std::thread::current().id(), baseline, both, old, new))
                .unwrap();
        }
    ));
    let (owner, baseline, both, old, mut survivor) =
        rx.recv_timeout(rv::default_timeout()).unwrap();
    assert_ne!(owner, std::thread::current().id());
    let retired = old.generation();
    let live = survivor.generation();
    drop(old);
    let messages = test.receiver::<PluginInstruction>();
    let deadline = Instant::now() + rv::default_timeout();
    let (plugin, generation) = loop {
        if let PluginInstruction::PluginDispose(plugin, generation) = messages
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
            .0
        {
            break (plugin, generation);
        }
    };
    assert_eq!((plugin, generation), (id, retired));
    assert!(
        matches!(notification(retired,client,Event::InputReceived),PluginInstruction::PluginEvent(_,_,g,_) if g==retired)
    );
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    assert!(
        executor.execute_for_plugin_tagged(id, "before dispose", false, move |_, _, _| {
            assert_eq!(owner, std::thread::current().id());
            assert_eq!(generations(), both);
            tx.send(()).unwrap();
        })
    );
    rx.recv_timeout(rv::default_timeout()).unwrap();
    test.bridge.plugin_dispose(plugin, generation);
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    assert!(
        executor.execute_for_plugin_tagged(id, "after dispose", false, move |_, _, _| {
            let mut expected = baseline.clone();
            expected.insert(live);
            assert_eq!(generations(), expected);
            assert!(queued(live, client, Event::InputReceived).claim().is_some());
            assert_eq!(survivor.render(5, 40).unwrap(), b"survivor");
            survivor.dispose_with_cleanup(true);
            drop(survivor);
            assert_eq!(generations(), baseline);
            tx.send(std::thread::current().id()).unwrap();
        })
    );
    assert_eq!(rx.recv_timeout(rv::default_timeout()).unwrap(), owner);
    assert!(!messages
        .try_iter()
        .any(|(i, _)| matches!(i, PluginInstruction::PluginDispose(..))));
    executor.unregister_plugin(id);
}

pub(super) struct WatchdogGate {
    pub armed: tokio::sync::oneshot::Sender<Duration>,
    pub start: tokio::sync::oneshot::Receiver<()>,
    pub expired: tokio::sync::oneshot::Sender<()>,
}
static WATCHDOGS: std::sync::LazyLock<Mutex<HashMap<usize, WatchdogGate>>> =
    std::sync::LazyLock::new(Default::default);
pub(super) fn watchdog(cancel: &Arc<AtomicBool>) -> Option<WatchdogGate> {
    WATCHDOGS
        .lock()
        .unwrap()
        .remove(&(Arc::as_ptr(cancel) as usize))
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn active_unload_watchdog_retires_call() {
    use crate::plugin_process::{
        describe_observation::{self, Event as Phase},
        peer::{removed, Gate, Trace},
    };
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let client = ClientId::new(1);
    let context=test.context(1,1,r#"
        (yinz-declare-pane)
        (define (load config) (yinz-command (hash "Subscribe" (list "BeforeClose" "InputReceived"))))
        (define (update event) (yinz-command "GetPluginIds") #f)
        (define (unload) (yinz-command "GetPluginIds"))"#);
    let cancel = context.cancel.clone();
    let path = context.plugin_config.path.canonicalize().unwrap();
    let trace = Trace::default();
    let gate = Gate::new(&trace, &path);
    let (tx, rx) = crossbeam::channel::bounded(1);
    let (done, disposed) = crossbeam::channel::bounded(1);
    let _hook = describe_observation::observe(&path, move |_, g, _, event| match event {
        Phase::Interrupted => {
            let _ = tx.try_send(g);
        },
        Phase::Disposed => {
            removed(g);
            done.send((g, std::thread::current().id())).unwrap();
        },
        _ => {},
    });
    test.load(context).unwrap();
    let (running, subscriptions) = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin_and_subscriptions(id, client)
        .unwrap();
    assert!(subscriptions
        .lock()
        .unwrap()
        .contains(&EventType::BeforeClose));
    let (generation, tripped) = {
        let plugin = running.lock().unwrap();
        assert!(Arc::ptr_eq(&cancel, &plugin.env().cancel));
        (
            plugin.generation().unwrap(),
            plugin.env().cancel_tripped.clone(),
        )
    };
    assert!(!test
        .bridge
        .loading_plugins
        .iter()
        .any(|(pid, _)| *pid == id));
    let (armed, ready) = tokio::sync::oneshot::channel();
    let (go, start) = tokio::sync::oneshot::channel();
    let (expired, fired) = tokio::sync::oneshot::channel();
    assert!(WATCHDOGS
        .lock()
        .unwrap()
        .insert(
            Arc::as_ptr(&cancel) as usize,
            WatchdogGate {
                armed,
                start,
                expired
            }
        )
        .is_none());
    gate.enable();
    let (tx, failed) = crossbeam::channel::bounded(1);
    assert!(test.bridge.plugin_executor.execute_for_plugin_tagged(
        id,
        "active update",
        false,
        move |_, _, _| {
            let result = running.lock().unwrap().update(&Event::InputReceived);
            tx.send((result.is_err(), std::thread::current().id()))
                .unwrap();
        }
    ));
    gate.wait();
    test.bridge.unload_plugin(id).unwrap();
    assert!(!test.bridge.plugin_map.lock().unwrap().contains(id, client));
    let rt = yinz_bus::global_async_runtime::get_tokio_runtime();
    let grace = rt.block_on(async {
        tokio::time::timeout(rv::default_timeout(), ready)
            .await
            .unwrap()
            .unwrap()
    });
    assert_eq!(grace, Duration::from_secs(3));
    assert!(!cancel.load(Ordering::Acquire));
    assert!(!tripped.load(Ordering::Acquire));
    go.send(()).unwrap();
    rt.block_on(async {
        tokio::time::timeout(rv::default_timeout(), fired)
            .await
            .unwrap()
            .unwrap()
    });
    assert!(cancel.load(Ordering::Acquire));
    assert_eq!(rx.recv_timeout(rv::default_timeout()).unwrap(), generation);
    assert!(tripped.load(Ordering::Acquire));
    gate.reaped();
    drop(gate);
    let (error, owner) = failed.recv_timeout(rv::default_timeout()).unwrap();
    assert!(error);
    assert_eq!(
        disposed.recv_timeout(rv::default_timeout()).unwrap(),
        (generation, owner)
    );
    test.owner()
        .wait(|r| r.marked(owner, "plugin unregistered"));
    assert!(!test.bridge.plugin_executor.registered(id));
    trace.check(
        generation,
        &["Describe", "DescribeNames", "Load", "Update"],
        3,
    );
}

#[test]
fn manifest_reset_updates_subscribed_plugins_and_future_loads() {
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    let plugin = PluginId::new(1);
    test.connect(&[client]);
    test.bridge
        .reconfigure(
            client,
            Some(keybinds_binding('g')),
            Some(InputMode::Locked),
            None,
            None,
            None,
        )
        .unwrap();
    let context = test.peer_context(1, client.get(), "keys");
    assert_eq!(context.keybinds, keybinds_binding('g'));
    test.load(context).unwrap();
    let instructions = test.receiver::<PluginInstruction>();
    instructions.try_iter().for_each(drop);

    let keys = Keybinds::default();
    test.bridge
        .update_keybinds(client, Some(keys.clone()))
        .unwrap();
    test.settle(plugin);
    let instance = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(plugin, Some(client))
        .unwrap();
    assert_eq!(instance.lock().unwrap().env().keybinds, keys);
    assert!(sent_initial_keybinds(
        &instructions,
        plugin,
        client,
        instance.lock().unwrap().generation().unwrap()
    ));
    let next = test.peer_context(2, client.get(), "idle");
    assert_eq!(next.keybinds, keys);
    assert_eq!(next.default_mode, InputMode::Locked);
    test.bridge.unload_plugin(plugin).unwrap();
}

#[test]
fn shared_builtin_clients_keep_actor_settings() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let (owner, peer) = (ClientId::new(1), ClientId::new(2));
    test.connect(&[owner, peer]);
    for (client, key, mode) in [
        (owner, 'a', InputMode::Locked),
        (peer, 'b', InputMode::Pane),
    ] {
        test.bridge
            .reconfigure(
                client,
                Some(keybinds_binding(key)),
                Some(mode),
                None,
                None,
                None,
            )
            .unwrap();
    }
    let mut context = test.peer_context(1, owner.get(), "mode");
    context
        .plugin_config
        .initial_userspace_configuration
        .insert("shared", "true");
    test.load(context).unwrap();
    test.bridge.shared_plugin_ids.insert(id);
    let running = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(owner))
        .unwrap();
    running.lock().unwrap().env_mut().set_permissions(
        [
            PermissionType::RunActionsAsUser,
            PermissionType::ReadApplicationState,
        ]
        .into(),
    );
    let screen = test.receiver::<ScreenInstruction>();
    let (shutdown, _shutdown_rx) = tokio::sync::mpsc::channel(1);
    test.bridge
        .update_plugins(
            vec![(
                Some(id),
                Some(peer),
                Event::ModeUpdate(yinz_types::data::ModeInfo {
                    base_mode: Some(InputMode::Tab),
                    ..Default::default()
                }),
            )],
            shutdown,
        )
        .unwrap();
    let deadline = Instant::now() + rv::default_timeout();
    let mut routed = false;
    let mut rendered = false;
    while !routed || !rendered {
        let (instruction, _) = screen
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        match instruction {
            ScreenInstruction::ChangeModeForAllClients(InputMode::Normal, _) => routed = true,
            ScreenInstruction::PluginBytes(assets)
                if assets
                    .iter()
                    .any(|asset| asset.client_id == peer && asset.bytes == b"peer-mode") =>
            {
                rendered = true
            },
            _ => {},
        }
    }
    test.settle(id);
    assert_eq!(running.lock().unwrap().env().client_id, owner);
    let session = test.bridge.senders.session.clone();
    session.register_attachment(owner);
    session.register_attachment(peer);
    let release = test.hold_executor(id);
    let (shutdown, _shutdown_rx) = tokio::sync::mpsc::channel(1);
    test.bridge
        .update_plugins(
            vec![(
                Some(id),
                Some(peer),
                Event::ModeUpdate(yinz_types::data::ModeInfo {
                    base_mode: Some(InputMode::Normal),
                    ..Default::default()
                }),
            )],
            shutdown,
        )
        .unwrap();
    session.retire_attachment(peer);
    release.send(()).unwrap();
    test.settle(id);
    assert!(
        !running.lock().unwrap().is_unavailable(),
        "expired ModeUpdate entered the guest"
    );
    // Exercise retirement after actor selection, past the bridge's early check.
    session.register_attachment(peer);
    let (completed, delivery) = std::sync::mpsc::sync_channel(1);
    let selected = running.clone();
    let attachments = session.clone();
    test.bridge
        .plugin_executor
        .execute_for_plugin(id, move |_, _, _| {
            let mut plugin = selected.lock().unwrap();
            let previous = std::mem::replace(&mut plugin.env_mut().client_id, peer);
            attachments.retire_attachment(peer);
            let result = plugin.update(&Event::ModeUpdate(Default::default()));
            plugin.env_mut().client_id = previous;
            completed.send(result).unwrap();
        });
    assert!(!delivery
        .recv_timeout(rv::default_timeout())
        .unwrap()
        .unwrap());

    session.register_attachment(peer);
    test.bridge.remove_client(owner);
    test.settle(id);
    assert_eq!(
        running.lock().unwrap().env().actor_settings(),
        (keybinds_binding('b'), InputMode::Pane)
    );
}

#[test]
fn shared_initial_keybinds_replay_respects_lifetimes() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let owner = ClientId::new(1);
    let peer = ClientId::for_attachment(
        2,
        yinz_types::render_negotiation::AttachmentGeneration([1; 16]),
    );
    let replacement = ClientId::for_attachment(
        2,
        yinz_types::render_negotiation::AttachmentGeneration([2; 16]),
    );
    let session = test.bridge.senders.session.clone();
    session.register_attachment(owner);
    session.register_attachment(peer);
    test.connect(&[owner, peer]);
    for (client, key) in [(owner, 'a'), (peer, 'b')] {
        test.bridge
            .reserve_client_with_settings(client, keybinds_binding(key), InputMode::Normal);
    }
    test.bridge
        .reconfigure(
            ClientId::NONE,
            Some(keybinds_binding('s')),
            None,
            None,
            None,
            None,
        )
        .unwrap();
    let mut context = test.peer_context(1, owner.get(), "bindings");
    context
        .plugin_config
        .initial_userspace_configuration
        .insert("shared", "true");
    test.load(context).unwrap();
    test.bridge.shared_plugin_ids.insert(id);
    let running = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(owner))
        .unwrap();
    let generation = running.lock().unwrap().generation().unwrap();
    let instance = running.lock().unwrap().instance_id;
    let instructions = test.receiver::<PluginInstruction>();
    instructions.try_iter().for_each(drop);
    test.bridge
        .send_initial_keybinds_to_plugin(id, owner, instance, false);
    let requests: Vec<_> = instructions
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::InitialKeybinds(p, client, g, false)
                if p == id && g == generation =>
            {
                Some(client)
            },
            _ => None,
        })
        .collect();
    assert_eq!(requests, [owner, peer]);

    let screen = test.receiver::<ScreenInstruction>();
    let cursors = || {
        screen
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ScreenInstruction::ShowPluginCursor(plugin, client, position) if plugin == id => {
                    Some((client, position))
                },
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let (shutdown, _shutdown_rx) = tokio::sync::mpsc::channel(1);

    // Select the peer's real snapshot while it is attached, then retire it before Update.
    let selected = running.clone();
    let (completed, delivery) = std::sync::mpsc::sync_channel(1);
    test.bridge
        .plugin_executor
        .execute_for_plugin(id, move |senders, _, _| {
            let mut plugin = selected.lock().unwrap();
            let message = EventOrPipeMessage::InitialKeybinds(peer, generation, false);
            let (event, admission) = message.keybinds_event(plugin.env()).unwrap();
            assert_eq!(
                event,
                Event::InitialKeybinds(keybinds_binding('b').to_keybinds_vec())
            );
            senders.session.retire_attachment(peer);
            let result = apply_events_to_plugin(
                id,
                &[owner],
                &mut plugin,
                &[(peer, event, admission)],
                &mut vec![],
                senders.clone(),
            );
            completed.send(result).unwrap();
        });
    delivery
        .recv_timeout(rv::default_timeout())
        .unwrap()
        .unwrap();
    assert!(cursors().is_empty());
    session.register_attachment(peer);

    let release = test.hold_executor(id);
    test.bridge
        .deliver_initial_keybinds(id, peer, generation, false, shutdown.clone());
    session.retire_attachment(peer);
    session.register_attachment(replacement);
    test.connect(&[owner, replacement]);
    test.bridge
        .reserve_client_with_settings(replacement, keybinds_binding('r'), InputMode::Normal);
    test.bridge
        .deliver_initial_keybinds(id, replacement, generation, false, shutdown.clone());
    test.bridge
        .deliver_initial_keybinds(id, owner, generation, false, shutdown.clone());
    release.send(()).unwrap();
    test.settle(id);
    assert_eq!(
        cursors(),
        [(replacement, Some((4, 4))), (owner, Some((1, 1)))]
    );

    test.bridge.reload_plugin_with_id(id).unwrap();
    test.bridge
        .deliver_initial_keybinds(id, owner, generation, false, shutdown.clone());
    test.bridge
        .send_initial_keybinds_to_plugin(id, owner, instance, false);
    assert!(!instructions
        .try_iter()
        .any(|(instruction, _)| matches!(instruction, PluginInstruction::InitialKeybinds(..))));
    test.finish_reload(id);
    let current = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(owner))
        .unwrap();
    let current_generation = current.lock().unwrap().generation().unwrap();
    assert_ne!(current_generation, generation);
    test.bridge
        .deliver_initial_keybinds(id, owner, current_generation, false, shutdown.clone());
    test.settle(id);
    assert_eq!(cursors(), [(owner, Some((1, 1)))]);

    session.retire_attachment(owner);
    test.bridge
        .deliver_initial_keybinds(id, owner, current_generation, true, shutdown.clone());
    test.bridge.cache_plugin_events(id);
    test.bridge
        .deliver_initial_keybinds(id, owner, current_generation, true, shutdown.clone());
    test.bridge
        .apply_cached_events(vec![id], true, shutdown.clone())
        .unwrap();
    test.settle(id);
    assert_eq!(cursors(), [(owner, Some((5, 5))), (owner, Some((5, 5)))]);
    session.register_attachment(owner);

    test.bridge
        .reconfigure(
            replacement,
            Some(keybinds_binding('r')),
            None,
            None,
            None,
            None,
        )
        .unwrap();
    current
        .lock()
        .unwrap()
        .env_mut()
        .set_permissions([PermissionType::ReadApplicationState].into());
    test.bridge
        .cached_events_for_pending_plugins
        .entry(id)
        .or_default();
    test.bridge
        .update_plugins(
            vec![(
                Some(id),
                Some(owner),
                Event::CustomMessage("unsubscribe".into(), String::new()),
            )],
            shutdown.clone(),
        )
        .unwrap();
    test.bridge
        .deliver_initial_keybinds(id, owner, current_generation, false, shutdown.clone());
    test.bridge
        .update_plugins(
            vec![(
                Some(id),
                Some(replacement),
                Event::ModeUpdate(Default::default()),
            )],
            shutdown.clone(),
        )
        .unwrap();
    test.bridge
        .apply_cached_events(vec![id], false, shutdown)
        .unwrap();
    test.settle(id);
    assert_eq!(
        cursors(),
        [(owner, Some((2, 2))), (replacement, Some((3, 3)))],
        "the unsubscribe suppresses InitialKeybinds and restores the ModeUpdate bindings"
    );
}

#[test]
fn shared_reload_reselects_detached_owner_before_load() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let (owner, peer) = (ClientId::new(1), ClientId::new(2));
    let session = test.bridge.senders.session.clone();
    session.register_attachment(owner);
    session.register_attachment(peer);
    test.connect(&[peer, owner]);
    let mut context = test.peer_context(1, owner.get(), "startup-keys");
    context
        .plugin_config
        .initial_userspace_configuration
        .insert("shared", "true");
    context
        .plugin_config
        .initial_userspace_configuration
        .insert("label", "startup");
    test.load(context).unwrap();
    test.bridge.shared_plugin_ids.insert(id);
    let received = test.receiver::<PluginInstruction>();
    let load_actors = |id| {
        received
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PluginInstruction::PluginSubscribedToEvents(plugin, actor, ..) if plugin == id => {
                    Some(actor)
                },
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(load_actors(id), [owner]);
    test.bridge.reload_plugin_with_id(id).unwrap();
    test.finish_reload(id);
    assert_eq!(load_actors(id), [owner]);
    assert_eq!(test.bridge.all_plugin_ids(), [(id, owner)]);

    let previous = test.instance_id(id, owner);
    let release = test.hold_executor(id);
    test.bridge.reload_plugin_with_id(id).unwrap();
    session.retire_attachment(owner);
    test.bridge.remove_client(owner);
    test.bridge
        .reconfigure(
            peer,
            Some(keybinds_binding('b')),
            Some(InputMode::Pane),
            None,
            None,
            None,
        )
        .unwrap();
    release.send(()).unwrap();
    test.finish_reload(id);
    assert_ne!(test.instance_id(id, peer), previous);
    let running = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(peer))
        .unwrap();
    assert_eq!(
        running.lock().unwrap().env().actor_settings(),
        (keybinds_binding('b'), InputMode::Pane)
    );
    assert_eq!(test.bridge.all_plugin_ids(), [(id, peer)]);

    session.retire_attachment(peer);
    test.bridge.remove_client(peer);
    test.bridge
        .reconfigure(
            ClientId::NONE,
            Some(keybinds_binding('d')),
            Some(InputMode::Locked),
            None,
            None,
            None,
        )
        .unwrap();
    test.bridge.reload_plugin_with_id(id).unwrap();
    test.finish_reload(id);
    assert_eq!(test.bridge.all_plugin_ids(), [(id, peer)]);
    let fallback = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(peer))
        .unwrap();
    assert_eq!(
        fallback.lock().unwrap().env().actor_settings(),
        (keybinds_binding('d'), InputMode::Locked)
    );

    // Hold a replacement after Ready and declaration checking but before its map registration.
    for (number, late_join) in [(2, false), (3, true)] {
        if late_join {
            session.retire_attachment(owner);
            session.retire_attachment(peer);
            test.connect(&[]);
        } else {
            session.register_attachment(owner);
            session.register_attachment(peer);
            test.connect(&[owner, peer]);
        }
        test.bridge
            .reserve_client_with_settings(peer, keybinds_binding('b'), InputMode::Pane);
        let mut context = test.peer_context(number, owner.get(), "keys");
        context
            .plugin_config
            .initial_userspace_configuration
            .insert("shared", "true");
        let (entered, observing) = std::sync::mpsc::sync_channel(1);
        let (release, barrier) = std::sync::mpsc::sync_channel(1);
        let (completed, loaded) = std::sync::mpsc::sync_channel(1);
        let replacement = context.plugin_id;
        test.bridge.plugin_executor.execute_for_plugin(
            replacement,
            move |senders, map, clients| {
                let mut loader = PluginLoader::new(context, senders, map, clients);
                loader.before_register = Some(Box::new(move || {
                    entered.send(()).unwrap();
                    barrier
                        .recv_timeout(yinz_test_support::default_timeout())
                        .unwrap();
                }));
                completed.send(loader.start_replacement()).unwrap();
            },
        );
        observing.recv_timeout(rv::default_timeout()).unwrap();
        if late_join {
            session.register_attachment(peer);
            test.bridge.add_client(peer).unwrap();
        } else {
            session.retire_attachment(owner);
        }
        release.send(()).unwrap();
        let (actor, result) = loaded.recv_timeout(rv::default_timeout()).unwrap();
        result.unwrap();
        assert_eq!(actor, peer);
        assert_eq!(load_actors(replacement), [peer]);
    }
}

#[test]
fn compact_tooltip_selection_cannot_cross_parent_reload() {
    let mut test = TestBridge::new();
    let actor = ClientId::new(1);
    let parent = PluginId::new(1);
    test.connect(&[actor]);
    let bridge = &mut test.bridge;
    bridge.compact_parents.insert(parent, run_plugin());
    bridge.begin_plugin_load(parent);
    let (_, selected) = bridge.compact_candidate(parent).unwrap();

    let replacement = bridge.begin_plugin_load(parent);
    bridge
        .cached_events_for_pending_plugins
        .insert(parent, vec![]);
    let (shutdown, _rx) = tokio::sync::mpsc::channel(1);
    bridge
        .compact_toggle(false, parent, selected, actor, shutdown.clone(), None)
        .unwrap();
    assert!(bridge.cached_events_for_pending_plugins[&parent].is_empty());

    bridge
        .compact_toggle(false, parent, replacement, actor, shutdown, None)
        .unwrap();
    assert_eq!(bridge.cached_events_for_pending_plugins[&parent].len(), 1);
}

#[test]
fn compact_tooltip_queued_pair_retires_only_its_own_id() {
    queued_compact_tooltip("toggle_persisted_tooltip", false);
}

#[test]
fn compact_tooltip_queued_automatic_then_dismiss() {
    queued_compact_tooltip("launch_tooltip_if_not_launched", false);
}

#[test]
fn compact_tooltip_disconnect_before_placement() {
    queued_compact_tooltip("toggle_persisted_tooltip", true);
}

fn queued_compact_tooltip(first: &str, disconnect: bool) {
    let mut test = TestBridge::new();
    test.bridge.worker_image = Some(
        crate::plugin_authoring::worker::pin_server_executable()
            .unwrap()
            .into_test_companion(),
    );
    let (loader, actor) = (ClientId::new(1), ClientId::new(2));
    test.connect(&[loader, actor]);
    let mut run = RunPlugin {
        location: RunPluginLocation::Yinz(PluginTag::new("compact-bar")),
        ..Default::default()
    };
    run.configuration.insert("shared", "true");
    run.configuration.insert("tooltip", "Ctrl y");
    let (parent, _) = test
        .bridge
        .load_plugin(
            &Some(run.clone()),
            None,
            Size { rows: 1, cols: 120 },
            None,
            false,
            Some(loader),
            shown(),
        )
        .unwrap();
    test.finish_reload(parent);
    let instance = test.instance_id(parent, loader);
    let (_, generation) = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .instance_generation(parent, instance)
        .unwrap();
    let (shutdown, _rx) = tokio::sync::mpsc::channel(1);
    let launch = |bridge: &mut PluginBridge, name: &str| {
        let mut config = run.configuration.inner().clone();
        config.insert("is_tooltip".into(), "true".into());
        bridge
            .compact_launch(
                parent,
                (actor, instance, Some(generation)),
                yinz_types::data::MessageToPlugin {
                    message_name: name.into(),
                    plugin_config: config,
                    ..Default::default()
                },
                shutdown.clone(),
            )
            .unwrap();
    };
    let toggle = |bridge: &mut PluginBridge| launch(bridge, "toggle_persisted_tooltip");
    let child = PluginId::new(test.bridge.next_plugin_id);
    test.bridge.plugin_executor.register_plugin(child);
    let release = test.hold_executor(child);
    launch(&mut test.bridge, first);
    if disconnect {
        let done = yinz_test_support::Watched::new(false);
        let barrier = done.clone();
        test.bridge
            .plugin_executor
            .execute_for_plugin(child, move |_, _, _| *barrier.lock() = true);
        assert!(test
            .bridge
            .cached_events_for_pending_plugins
            .contains_key(&child));
        // Placement is queued before the executor runs. Hold it across disconnect.
        let queued = test
            .receiver::<ScreenInstruction>()
            .try_iter()
            .find_map(|(event, _)| match event {
                ScreenInstruction::AddPlugin(request) if request.plugin_id == child => {
                    Some(request)
                },
                _ => None,
            })
            .unwrap();
        test.bridge.remove_client(actor);
        assert!(queued.owned_tooltip);
        assert_eq!(queued.client_id, Some(actor));
        release.send(()).unwrap();
        done.wait_until(
            "cancelled tooltip load drained",
            rv::default_timeout(),
            |ready| ready.then_some(()),
        );
        assert!(!test
            .bridge
            .cached_events_for_pending_plugins
            .contains_key(&child));
        assert!(!test.bridge.tooltips.contains_key(&child));
        assert!(test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .owner_client_ids_of_plugin_id(child)
            .is_empty());
        assert!(!test.receiver::<ScreenInstruction>().try_iter().any(|(event,_)| matches!(event, ScreenInstruction::AddPlugin(request) if request.plugin_id == child)));
        return;
    }
    let before = test.bridge.cached_events_for_pending_plugins[&child].len();
    let (_, load) = test.bridge.compact_candidate(parent).unwrap();
    test.bridge
        .compact_toggle(true, parent, load, loader, shutdown.clone(), None)
        .unwrap();
    assert!(!test.bridge.closing_tooltips.contains(&child));
    for destination in [Some(child), None] {
        test.bridge
            .pipe_messages(
                vec![(
                    destination,
                    Some(actor),
                    PipeMessage::new(
                        PipeSource::Plugin(parent),
                        "toggle_persisted_tooltip",
                        &None,
                        &None,
                        true,
                    ),
                )],
                shutdown.clone(),
                None,
            )
            .unwrap();
    }
    assert_eq!(
        test.bridge.cached_events_for_pending_plugins[&child].len(),
        before
    );
    toggle(&mut test.bridge);
    assert!(test.bridge.closing_tooltips.contains(&child));
    let replacement = PluginId::new(test.bridge.next_plugin_id);
    test.bridge
        .compact_toggle(true, parent, load, actor, shutdown.clone(), None)
        .unwrap();
    assert_eq!(PluginId::new(test.bridge.next_plugin_id), replacement);
    toggle(&mut test.bridge);
    assert_ne!(replacement, child);
    release.send(()).unwrap();
    test.finish_reload(child);
    test.finish_reload(replacement);
    let closes: Vec<_> = test
        .receiver::<ScreenInstruction>()
        .try_iter()
        .filter_map(|(event, _)| match event {
            ScreenInstruction::CloseSelf(id, client) => Some((id, client)),
            _ => None,
        })
        .collect();
    assert_eq!(closes, vec![(child, actor)]);
    test.bridge.unload_plugin(child).unwrap();
    assert_eq!(
        test.bridge
            .plugin_map
            .lock()
            .unwrap()
            .owner_client_ids_of_plugin_id(replacement),
        vec![actor]
    );
    assert!(!test.bridge.plugin_is_shared(&replacement));
    assert!(test
        .bridge
        .instances_for_run(&test.bridge.tooltips[&replacement].1)
        .is_empty());
    test.bridge.remove_client(actor);
    let recycled = ClientId::for_attachment(
        2,
        yinz_types::render_negotiation::AttachmentGeneration([9; 16]),
    );
    test.connect(&[loader, recycled]);
    // A queued callback from the old attachment must not create a child for its successor.
    toggle(&mut test.bridge);
    assert!(test.bridge.tooltips.is_empty());
    assert!(!test
        .bridge
        .cached_events_for_pending_plugins
        .contains_key(&replacement));
}
