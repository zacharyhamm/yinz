//! A client that detaches ends its instances. Each runs `BeforeClose` and `unload` first, as at
//! an unload, while everyone else already takes it for gone.
use super::*;

const HOUR: Duration = Duration::from_secs(3600);
const ONE: ClientId = ClientId::new(1);
const TWO: ClientId = ClientId::new(2);

/// A strict peer in a directory of its own, and what it wrote there.
struct Peer {
    plugin: PluginId,
    directory: PathBuf,
}

/// One instance of a [`Peer`].
struct Instance {
    generation: u64,
    /// Sets how long a call of this instance may outlast its client.
    grace: Box<dyn Fn(Duration) + Send>,
}

impl Peer {
    /// Load `plugin` for `client`. Its calls may outlast the client by an hour, so that only a
    /// test which shortens that sees an interruption.
    fn load(test: &mut TestBridge, plugin: u32, client: ClientId, args: &str) -> (Self, Instance) {
        let directory = test._dirs[0].path().canonicalize().unwrap();
        let directory = directory.join(format!("strict-{plugin}"));
        std::fs::create_dir_all(&directory).unwrap();
        let pane = args.contains("render");
        let (context, _) = strict_peer_in(test, directory.clone(), plugin, client, pane, args);
        test.load(context).unwrap();
        let peer = Self {
            plugin: PluginId::new(plugin),
            directory,
        };
        let instance = peer.instance(test, client);
        (instance.grace)(HOUR);
        (peer, instance)
    }

    /// The instance of `client`, which from here on hears `BeforeClose` and custom messages.
    fn instance(&self, test: &TestBridge, client: ClientId) -> Instance {
        let map = test.bridge.plugin_map.lock().unwrap();
        let (running, subscriptions) = map
            .get_running_plugin_and_subscriptions(self.plugin, client)
            .unwrap();
        let heard = [EventType::BeforeClose, EventType::CustomMessage];
        subscriptions.lock().unwrap().extend(heard);
        let running = running.lock().unwrap();
        Instance {
            generation: running.generation().unwrap(),
            grace: Box::new(running.departure_grace()),
        }
    }

    /// The calls to one instance, as the client they were for and the operation. An update is
    /// named by its event.
    fn calls(&self, instance: &Instance) -> Vec<(u32, String)> {
        let log = std::fs::read_to_string(self.directory.join("v1_peer.log")).unwrap_or_default();
        // The last line can still be on its way.
        let lines = log
            .split_inclusive('\n')
            .filter(|line| line.ends_with('\n'));
        let calls = lines.filter_map(|line| {
            let message: serde_json::Value = serde_json::from_str(line).unwrap();
            let call = message.get("Call")?;
            if call["generation"] != instance.generation {
                return None;
            }
            let mut name = &call["operation"];
            if let Some(event) = name.pointer("/Update/event") {
                name = event;
            }
            let name = match name {
                serde_json::Value::Object(fields) => fields.keys().next().unwrap(),
                name => name.as_str().unwrap(),
            };
            Some((
                call["actor"]["id"].as_u64().unwrap_or(0) as u32,
                name.to_owned(),
            ))
        });
        calls.collect()
    }

    fn heard(&self, instance: &Instance, name: &str) -> usize {
        let calls = self.calls(instance);
        calls.iter().filter(|(_, call)| call == name).count()
    }

    fn wait_for_call(&self, instance: &Instance, name: &str) {
        let events = FileEvents::new(&self.directory);
        events.wait(name, || self.heard(instance, name) > 0);
    }

    /// The instances that saved their state, each with how often it had heard `BeforeClose`.
    fn saved(&self) -> Vec<(u64, u32)> {
        let saved = std::fs::read_to_string(self.directory.join("v1_peer.saved"));
        let lines = saved.unwrap_or_default();
        let saved = lines.lines().map(|line| {
            let (generation, closed) = line.split_once(' ').unwrap();
            (generation.parse().unwrap(), closed.parse().unwrap())
        });
        saved.collect()
    }

    /// Send a message to the instance of `client`, whose answer the receiver gets when the call
    /// ends.
    fn send(
        &self,
        test: &TestBridge,
        client: ClientId,
        message: &str,
    ) -> std::sync::mpsc::Receiver<Result<bool>> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let plugin = self.plugin;
        let event = Event::CustomMessage(message.into(), String::new());
        let accepted = test.bridge.plugin_executor.execute_for_plugin_tagged(
            plugin,
            "message",
            false,
            move |_, map, _| {
                let running = map
                    .lock()
                    .unwrap()
                    .get_running_plugin(plugin, Some(client))
                    .unwrap();
                let mut running = running.lock().unwrap();
                let _ = sender.send(running.update(&event));
            },
        );
        assert!(accepted);
        receiver
    }

    /// Start a call that does not return by itself, and wait until the plugin is in it.
    fn enter(
        &self,
        test: &TestBridge,
        client: ClientId,
        instance: &Instance,
        message: &str,
    ) -> std::sync::mpsc::Receiver<Result<bool>> {
        let answer = self.send(test, client, message);
        self.wait_for_call(instance, "CustomMessage");
        answer
    }
}

fn is_running(answer: &std::sync::mpsc::Receiver<Result<bool>>) -> bool {
    matches!(answer.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty))
}

fn ended(answer: &std::sync::mpsc::Receiver<Result<bool>>) -> Result<bool> {
    answer.recv_timeout(rv::default_timeout()).unwrap()
}

/// What an instance is called for from the time its client leaves.
fn cleanup_calls(client: ClientId) -> Vec<(u32, String)> {
    // Asking whether the unload is done is not work for anyone.
    [
        (client.get(), "BeforeClose"),
        (client.get(), "Unload"),
        (0, "UnloadStatus"),
        (client.get(), "Cancel"),
    ]
    .map(|(actor, call)| (actor, call.to_owned()))
    .into()
}

#[test]
fn a_departing_client_ends_its_instance_with_both_hooks_and_nothing_else() {
    let mut test = TestBridge::new();
    test.connect(&[ONE, TWO]);
    let (peer, one) = Peer::load(&mut test, 1, ONE, "render --sized");
    let (_, two) = Peer::load(&mut test, 1, TWO, "render --sized");
    test.settle(peer.plugin);
    let before = [&one, &two].map(|instance| peer.calls(instance));
    let _ = frames_by_client(&mut test, peer.plugin);
    let screen = test.receiver::<ScreenInstruction>();

    test.bridge.remove_client(ONE);
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    let message = Event::CustomMessage("news".into(), String::new());
    test.bridge
        .update_plugins(vec![(Some(peer.plugin), None, message)], shutdown)
        .unwrap();
    test.settle(peer.plugin);

    let of_cleanup = peer.calls(&one).split_off(before[0].len());
    // The renderer forgets the client before the first hook.
    let hooks = of_cleanup.iter().filter(|(_, call)| call != "RetireClient");
    assert_eq!(
        hooks.cloned().collect::<Vec<_>>(),
        cleanup_calls(ONE),
        "{of_cleanup:?}"
    );
    assert_eq!(peer.saved(), [(one.generation, 1)]);
    // The other client's instance runs on, and is the only one that hears and draws.
    let of_other = peer.calls(&two).split_off(before[1].len());
    assert_eq!(of_other[0], (TWO.get(), "CustomMessage".to_owned()));
    for hook in ["BeforeClose", "Unload"] {
        assert_eq!(peer.heard(&two, hook), 0);
    }
    let sent: Vec<_> = screen.try_iter().map(|(sent, _)| sent).collect();
    let drawn = sent.iter().filter_map(|sent| match sent {
        ScreenInstruction::PluginBytes(assets) => Some(assets),
        _ => None,
    });
    assert!(drawn.flatten().all(|asset| asset.client_id == TWO));
    // A hook can intercept keys for the client that is gone.
    assert!(sent.iter().any(|sent| matches!(
        sent,
        ScreenInstruction::ClearKeyPressesIntercepts(plugin, Some(ONE)) if *plugin == peer.plugin
    )));
    assert!(test.errors().is_empty());
    test.bridge.unload_plugin(peer.plugin).unwrap();
    test.wait_for_executor(peer.plugin);
    assert_eq!(peer.saved(), [(one.generation, 1), (two.generation, 1)]);
}

#[test]
fn a_call_that_ends_within_the_grace_is_not_interrupted() {
    let mut test = TestBridge::new();
    test.connect(&[ONE]);
    let (peer, one) = Peer::load(&mut test, 1, ONE, "");
    let answer = peer.enter(&test, ONE, &one, "hold");
    test.bridge.remove_client(ONE);
    assert!(is_running(&answer), "remove_client waits for no plugin");
    // To everyone else the instance is gone already.
    assert!(!test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .contains(peer.plugin, ONE));
    std::fs::write(peer.directory.join("v1_peer.release"), "").unwrap();
    assert!(!ended(&answer).unwrap());
    test.settle(peer.plugin);
    assert_eq!(peer.saved(), [(one.generation, 1)]);
}

#[test]
fn a_call_that_outlasts_the_grace_is_interrupted_and_loses_both_hooks() {
    crate::plugin_process::peer::capture_history();
    let mut test = TestBridge::new();
    test.connect(&[ONE, TWO]);
    let (peer, one) = Peer::load(&mut test, 1, ONE, "");
    let (_, two) = Peer::load(&mut test, 1, TWO, "");
    let answer = peer.enter(&test, ONE, &one, "loop");
    test.bridge.remove_client(ONE);
    assert!(is_running(&answer), "remove_client waits for no plugin");
    (one.grace)(Duration::ZERO);
    ended(&answer).unwrap_err();
    test.settle(peer.plugin);
    for hook in ["BeforeClose", "Unload"] {
        assert_eq!(peer.heard(&one, hook), 0);
    }
    assert!(peer.saved().is_empty());
    // The interruption is this instance's alone.
    assert!(!ended(&peer.send(&test, TWO, "news")).unwrap());
    test.bridge.unload_plugin(peer.plugin).unwrap();
    test.wait_for_executor(peer.plugin);
    assert_eq!(peer.saved(), [(two.generation, 1)]);
    let log = crate::plugin_process::peer::history(&peer.directory.join("plugin.kdl"));
    assert!(
        log.contains("has not returned from its entrypoint 0ns after its client detached"),
        "{log}"
    );
}

/// `BeforeClose` gets the grace as well, and `unload` does not follow one that was interrupted.
#[test]
fn a_hook_that_outlasts_the_grace_is_interrupted() {
    let mut test = TestBridge::new();
    test.connect(&[ONE]);
    let (peer, one) = Peer::load(&mut test, 1, ONE, "--loop-close");
    test.bridge.remove_client(ONE);
    peer.wait_for_call(&one, "BeforeClose");
    (one.grace)(Duration::ZERO);
    test.settle(peer.plugin);
    assert_eq!(peer.heard(&one, "Unload"), 0);
    assert!(peer.saved().is_empty());
}

#[test]
fn a_failed_instance_runs_no_hook_when_its_client_leaves() {
    let mut test = TestBridge::new();
    test.connect(&[ONE]);
    let (peer, one) = Peer::load(&mut test, 1, ONE, "");
    on_executor(&test, peer.plugin, |running| running.mark_failed());
    test.bridge.remove_client(ONE);
    test.settle(peer.plugin);
    for hook in ["BeforeClose", "Unload"] {
        assert_eq!(peer.heard(&one, hook), 0);
    }
    assert!(peer.saved().is_empty());
}

/// A plugin that is still in `load` has nothing to save, so it gets neither the grace nor a hook.
#[test]
fn a_load_for_a_departed_client_ends_without_cleanup() {
    let mut test = TestBridge::new();
    test.connect(&[ONE]);
    let cancel = test.bridge.reserve_client(ONE);
    let directory = test._dirs[0].path().canonicalize().unwrap();
    let (mut context, log) = strict_peer_in(&mut test, directory, 1, ONE, false, "--loop-load");
    context.client_cancel = cancel;
    let plugin = context.plugin_id;
    let events = FileEvents::new(log.parent().unwrap());
    let (sender, loaded) = std::sync::mpsc::channel();
    assert!(test.bridge.plugin_executor.execute_for_plugin_tagged(
        plugin,
        "looping load",
        false,
        move |senders, map, clients| {
            let loader = PluginLoader::new(context, senders, map, clients);
            let _ = sender.send(loader.without_connected_clients().start_plugin());
        },
    ));
    let operations = || {
        if log.exists() {
            wire_ops(&log)
        } else {
            vec![]
        }
    };
    events.wait("the load", || {
        // A line that is still being written does not parse yet.
        std::fs::read_to_string(&log).is_ok_and(|text| text.ends_with('\n'))
            && operations().contains(&"Load".to_owned())
    });
    test.bridge.remove_client(ONE);
    let _ = loaded.recv_timeout(rv::default_timeout()).unwrap();
    test.settle(plugin);
    assert_eq!(operations().last().unwrap(), "Load");
    assert!(!log.with_extension("saved").exists());
}

/// The interrupted hook must not keep the session from ending.
#[test]
fn a_shutdown_interrupts_a_cleanup_that_a_detach_started() {
    let mut test = TestBridge::new();
    test.connect(&[ONE]);
    let (peer, one) = Peer::load(&mut test, 1, ONE, "--loop-close");
    test.bridge.remove_client(ONE);
    peer.wait_for_call(&one, "BeforeClose");
    let deadline = Instant::now() + rv::default_timeout();
    test.bridge.cleanup(deadline);
    // Runs on the looping plugin's thread, so only an interruption lets it.
    let (sender, done) = std::sync::mpsc::channel();
    let executor = test.bridge.plugin_executor.clone();
    let other = PluginId::new(2);
    executor.register_plugin(other);
    drop(executor);
    test.bridge
        .plugin_executor
        .execute_for_plugin(other, move |_, _, _| sender.send(()).unwrap());
    done.recv_timeout(rv::default_timeout()).unwrap();
    test.bridge.wait_for_cleanup(deadline);
    assert!(Instant::now() < deadline);
    assert_eq!(peer.heard(&one, "Unload"), 0);
    assert!(peer.saved().is_empty());
}

/// The parent has its worker save, and hears so while it unloads. The worker is ordered to stop
/// only then, in the middle of a call that would not end, and gets no grace of its own.
#[test]
fn a_worker_serves_its_parent_until_the_cleanup_is_over() {
    let mut test = TestBridge::new();
    test.connect(&[ONE]);
    let root = test._dirs[0].path().canonicalize().unwrap();
    let directory = yinz_test_support::stage_sdk_peer(&root, "saver", "workers \"disk\"");
    let saved = directory.join("saved");
    let run = RunPlugin {
        location: RunPluginLocation::File(directory),
        ..Default::default()
    };
    let config = test.bridge.select_plugin(&run).unwrap();
    let context = test.selected_context(1, ONE, config, false);
    let plugin = context.plugin_id;
    test.load(context).unwrap();
    on_executor(&test, plugin, |running| running.departure_grace()(HOUR));
    test.bridge.remove_client(ONE);
    // Disposal joins the worker, so its loop has ended when the thread is free again.
    test.settle(plugin);
    assert_eq!(
        std::fs::read_to_string(saved).unwrap(),
        "worker saves\nparent hears it while unloading\nworker loops\n"
    );
}

/// Fixes how many threads the bridges of this test run plugins on.
struct ExecutorThreads;
impl ExecutorThreads {
    fn new(threads: usize) -> Self {
        crate::plugin_bridge::TEST_EXECUTOR_THREADS.with(|fixed| fixed.set(threads));
        Self
    }
}
impl Drop for ExecutorThreads {
    fn drop(&mut self) {
        crate::plugin_bridge::TEST_EXECUTOR_THREADS.with(|fixed| fixed.set(0));
    }
}

/// Another client attaches while a plugin still loops for the one that left. The attachment does
/// not wait. Whatever shares the plugin's thread does, until the loop is interrupted.
#[test]
fn reconnecting_waits_only_for_loads_on_the_thread_of_a_looping_plugin() {
    for threads in [1, 2] {
        let _threads = ExecutorThreads::new(threads);
        let mut test = TestBridge::new();
        test.connect(&[ONE]);
        let (a, old_a) = Peer::load(&mut test, 1, ONE, "");
        let (b, old_b) = Peer::load(&mut test, 2, ONE, "");
        let answer = a.enter(&test, ONE, &old_a, "loop");
        test.bridge.remove_client(ONE);
        test.bridge.add_client(TWO).unwrap();
        assert!(is_running(&answer), "an attachment waits for no plugin");
        let is_loaded = |test: &TestBridge, peer: &Peer| {
            let map = test.bridge.plugin_map.lock().unwrap();
            map.contains(peer.plugin, TWO)
        };
        if threads == 2 {
            test.wait_for_executor(b.plugin);
            assert!(is_loaded(&test, &b));
        } else {
            assert!(!is_loaded(&test, &b));
        }
        assert!(is_running(&answer) && !is_loaded(&test, &a));

        (old_a.grace)(Duration::ZERO);
        ended(&answer).unwrap_err();
        for peer in [&a, &b] {
            test.wait_for_executor(peer.plugin);
            assert!(is_loaded(&test, peer));
            let new = peer.instance(&test, TWO);
            assert!(!ended(&peer.send(&test, TWO, "news")).unwrap());
            assert_eq!(peer.heard(&new, "CustomMessage"), 1);
        }
        for hook in ["BeforeClose", "Unload"] {
            assert_eq!(a.heard(&old_a, hook), 0);
        }
        assert!(a.saved().is_empty());
        assert_eq!(b.saved(), [(old_b.generation, 1)]);
    }
}
