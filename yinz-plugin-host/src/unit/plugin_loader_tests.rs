use super::*;
use std::sync::mpsc::{self, Receiver, SyncSender};

const SOURCE: &str = r#"
(yinz-declare-pane)
(define state "ready")
(define (load config) (yinz-command (hash "Subscribe" '("ConfigWasWrittenToDisk"))))
(define (update event) (set! state "updated") #t)
(define (render rows columns) (string-append "size " state ";"))
"#;

struct HeldLoad {
    release: SyncSender<()>,
    done: Receiver<(Result<()>, usize)>,
}

impl HeldLoad {
    fn start(test: &TestBridge, context: LoadingContext) -> Self {
        Self::start_with_hook(test, context, |loader, hook| {
            loader.before_register = Some(hook);
        })
    }

    fn start_with_hook(
        test: &TestBridge,
        context: LoadingContext,
        install: fn(&mut PluginLoader, Box<dyn FnOnce() + Send>),
    ) -> Self {
        let (entered, started) = mpsc::sync_channel(1);
        let (release, gate) = mpsc::sync_channel(1);
        let (done, completion) = mpsc::channel();
        test.bridge.plugin_executor.execute_for_plugin_tagged(
            context.plugin_id,
            "load",
            false,
            move |senders, map, clients| {
                let mut loader = PluginLoader::new(context, senders, map, clients);
                install(
                    &mut loader,
                    Box::new(move || {
                        entered.send(()).unwrap();
                        gate.recv_timeout(yinz_test_support::default_timeout())
                            .unwrap();
                    }),
                );
                let result = loader.start_plugin();
                drop(loader);
                done.send((result, crate::plugin_process::runtime_count()))
                    .unwrap();
            },
        );
        started.recv_timeout(rv::default_timeout()).unwrap();
        Self {
            release,
            done: completion,
        }
    }

    fn finish(self) -> (Result<()>, usize) {
        self.release.send(()).unwrap();
        self.wait()
    }

    fn wait(self) -> (Result<()>, usize) {
        self.done.recv_timeout(rv::default_timeout()).unwrap()
    }
}

impl Drop for HeldLoad {
    fn drop(&mut self) {
        // Release the executor even if a regression assertion fails while initialization is held.
        let _ = self.release.try_send(());
    }
}

fn initial_ticks(test: &TestBridge) {
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    for (instruction, _) in test.receiver::<PluginInstruction>().try_iter() {
        if let PluginInstruction::PluginTick(id, _, generation) = instruction {
            test.bridge.plugin_tick(id, generation, shutdown.clone());
        }
    }
}

#[test]
fn loading_context_uses_canonical_file_identity_for_storage_and_cache() {
    let test = TestBridge::new();
    let cwd = std::env::current_dir().unwrap();
    let directory = tempfile::tempdir_in(&cwd).unwrap();
    let absolute =
        yinz_test_support::stage_sdk_peer(directory.path(), "idle", "").join("plugin.kdl");
    let relative = absolute.strip_prefix(&cwd).unwrap().to_owned();
    let alias = directory.path().join("linked");
    std::os::unix::fs::symlink(absolute.parent().unwrap(), &alias).unwrap();
    let link = alias.join("plugin.kdl");
    let location = RunPluginLocation::File(absolute.clone());
    let key = yinz_types::input::plugins::native_key("yinz-manifest", &absolute);
    let owner = Url::parse(&key).unwrap();
    use sha2::{Digest, Sha256};
    let cache = crate::test_env::test_paths()
        .cache_dir()
        .to_path_buf()
        .join(format!(
            "manifest-{}",
            Sha256::digest(key.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        ))
        .join("plugin_cache");

    assert!(relative.is_relative());
    for (id, path) in [(1, relative), (2, absolute), (3, link)] {
        let run = yinz_runtime::plugin_location::run_plugin_from_url_unresolved(
            &format!("file:{}", path.display()),
            None,
        )
        .unwrap();
        let context = LoadingContext::new(
            &test.bridge,
            None,
            test.bridge.select_plugin(&run).unwrap(),
            PluginId::new(id),
            ClientId::new(1),
            None,
            Size { rows: 5, cols: 20 },
        )
        .unwrap();

        // These values must agree before loading reads and resolves the source file.
        assert_eq!(context.plugin_config.location, location);
        assert_eq!(context.data_owner, owner);
        assert_eq!(context.plugin_own_cache_dir, cache);
        let metadata = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .reload_metadata(PluginId::new(id))
            .unwrap();
        assert_eq!(metadata.data_owner, owner);
        assert_eq!(metadata.cache_dir, cache);
    }
}

#[test]
fn initialization_does_not_block_another_plugins_event_render_or_load() {
    let mut test = TestBridge::new();
    let first = test.peer_context(1, 1, "ready");
    test.load(first).unwrap();
    initial_ticks(&test);
    test.settle(PluginId::new(1));
    assert_eq!(frames(&mut test, PluginId::new(1)), ["size ready"]);

    let pending = test.peer_context(2, 1, "ready");
    let held = HeldLoad::start(&test, pending);
    assert!(
        test.bridge.plugin_map.try_lock().is_ok(),
        "initialization holds the session map"
    );
    let third = test.peer_context(3, 1, "ready");
    test.load(third).unwrap();
    initial_ticks(&test);
    test.settle(PluginId::new(3));
    assert_eq!(frames(&mut test, PluginId::new(3)), ["size ready"]);

    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge
        .update_plugins(
            vec![(
                Some(PluginId::new(1)),
                Some(ClientId::new(1)),
                Event::ConfigWasWrittenToDisk,
            )],
            shutdown,
        )
        .unwrap();
    test.settle(PluginId::new(1));
    assert_eq!(frames(&mut test, PluginId::new(1)), ["size updated"]);
    assert!(!test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .contains(PluginId::new(2), ClientId::new(1)));

    let (loaded, runtimes) = held.finish();
    loaded.unwrap();
    assert_eq!(runtimes, 1);
    initial_ticks(&test);
    test.settle(PluginId::new(2));
    assert_eq!(frames(&mut test, PluginId::new(2)), ["size ready"]);
}

#[test]
fn unload_during_initialization_cannot_publish_or_resurrect_metadata() {
    for reload_first in [false, true] {
        let mut test = TestBridge::new();
        let context = test.peer_context(1, 1, "ready");
        let id = context.plugin_id;
        let url = yinz_runtime::plugin_location::location_url(&context.plugin_config.location)
            .to_string();
        let path = context.plugin_own_data_dir.clone();
        test.bridge.loading_plugins.insert((id, run_plugin()));
        let held = HeldLoad::start(&test, context);
        if reload_first {
            test.bridge.reload_plugin_with_id(id).unwrap();
        }
        test.bridge.unload_plugin(id).unwrap();
        // Queue the barrier before releasing initialization, while the executor is still assigned.
        let (done, finished) = mpsc::channel();
        assert!(test.bridge.plugin_executor.execute_for_plugin_tagged(
            id,
            "after unload",
            false,
            move |_, _, _| done.send(crate::plugin_process::runtime_count()).unwrap(),
        ));
        let (loaded, runtimes) = held.finish();
        let remaining = finished.recv_timeout(rv::default_timeout()).unwrap();
        assert!(loaded
            .unwrap_err()
            .to_string()
            .contains(crate::plugin_map::CANCELLED_BY_HOST));
        assert_eq!(runtimes, 0, "cancelled initialization retained a worker");
        assert_eq!(remaining, 0, "queued reload retained a worker");
        assert!(!path.exists());
        assert!(test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .plugin_ids()
            .is_empty());
        assert!(test.bridge.all_plugin_ids().is_empty());
        assert!(test.bridge.get_plugin_ids_for_url(&url).unwrap().is_empty());
        assert!(!test
            .receiver::<PluginInstruction>()
            .try_iter()
            .any(|(i, _)| matches!(i, PluginInstruction::PluginTick(..))));
    }
}

#[test]
fn reload_during_initialization_rejects_the_superseded_loader() {
    let mut test = TestBridge::new();
    test.bridge.add_client(ClientId::new(1)).unwrap();
    let context = test.peer_context(1, 1, "ready");
    let id = context.plugin_id;
    test.bridge.loading_plugins.insert((id, run_plugin()));
    let held = HeldLoad::start(&test, context);
    test.bridge.reload_plugin_with_id(id).unwrap();
    let (loaded, runtimes) = held.finish();
    assert!(loaded
        .unwrap_err()
        .to_string()
        .contains(crate::plugin_map::CANCELLED_BY_HOST));
    assert_eq!(runtimes, 0, "superseded initialization retained a worker");
    test.finish_reload(id);
    assert_eq!(test.bridge.all_plugin_ids(), [(id, ClientId::new(1))]);
    assert_eq!(frames(&mut test, id), ["size ready"]);
}

#[test]
fn stale_reload_cannot_dispose_a_newer_runtime() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let client = ClientId::new(1);
    test.bridge.add_client(client).unwrap();
    let original = test.peer_context(1, 1, "ready");
    drop(original);
    let (entered, started) = mpsc::sync_channel(1);
    let (replace, replacement) = mpsc::sync_channel(1);
    let (loaded, current) = mpsc::sync_channel(1);
    test.bridge.plugin_executor.execute_for_plugin_tagged(
        id,
        "newer prepared load",
        false,
        move |senders, map, clients| {
            entered.send(()).unwrap();
            let context = replacement
                .recv_timeout(yinz_test_support::default_timeout())
                .unwrap();
            PluginLoader::new(context, senders, map.clone(), clients)
                .start_plugin()
                .unwrap();
            loaded
                .send(
                    map.lock()
                        .unwrap()
                        .get_running_plugin(id, Some(client))
                        .unwrap(),
                )
                .unwrap();
        },
    );
    started.recv_timeout(rv::default_timeout()).unwrap();
    // Repository preparation can enqueue an older reload after a newer load already owns the executor.
    test.bridge.reload_plugin_with_id(id).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    test.bridge.cancel_tokens.insert(id, cancel.clone());
    test.bridge
        .plugin_map
        .lock()
        .unwrap()
        .set_load_token(id, cancel);
    test.bridge.begin_plugin_load(id);
    let context = test.peer_context(1, 1, "ready");
    replace.send(context).unwrap();
    let current = current.recv_timeout(rv::default_timeout()).unwrap();
    test.settle(id);

    assert!(!current.lock().unwrap().is_disposed());
    let published = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(client))
        .unwrap();
    assert!(Arc::ptr_eq(&current, &published));
    assert!(!test
        .receiver::<PluginInstruction>()
        .try_iter()
        .any(|(instruction, _)| {
            matches!(
                instruction,
                PluginInstruction::ReleasePluginInstancePipes(..)
            )
        }));
    test.finish_reload(id);
    assert_eq!(frames(&mut test, id), ["size ready"]);
}

fn configured_keybinds(mode: InputMode) -> Keybinds {
    let mut keybinds = Keybinds::default();
    keybinds.get_input_mode_mut(&mode).insert(
        yinz_types::keys::KeyWithModifier::new(yinz_types::keys::BareKey::Char('x')),
        vec![yinz_types::input::actions::Action::NoOp],
    );
    keybinds
}

#[test]
fn reconfigure_snapshot_and_publication_exclude_instance_registration() {
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    let running = test.peer_context(1, 1, "ready");
    test.load(running).unwrap();
    let pending = test.peer_context(2, 1, "ready");
    let held = HeldLoad::start(&test, pending);
    let map = test.bridge.plugin_map.clone();
    let release = held.release.clone();
    test.bridge.after_reconfigure_snapshot = Some(Box::new(move || {
        assert!(
            matches!(map.try_lock(), Err(std::sync::TryLockError::WouldBlock)),
            "registration can slip between the snapshot and configuration publication"
        );
        release.send(()).unwrap();
    }));
    test.bridge
        .reconfigure(
            client,
            Some(configured_keybinds(InputMode::Locked)),
            Some(InputMode::Locked),
            Some(TerminalAction::RunCommand(
                yinz_types::input::command::RunCommand {
                    command: PathBuf::from("/usr/bin/true"),
                    ..Default::default()
                },
            )),
            Some("updated-layouts".into()),
            Some("updated-plugins".into()),
        )
        .unwrap();
    held.wait().0.unwrap();

    // The first instance registered before publication; the second registers after it.
    for id in [PluginId::new(1), PluginId::new(2)] {
        test.settle(id);
        let plugin = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(id, Some(client))
            .unwrap();
        let plugin = plugin.lock().unwrap();
        let env = plugin.env();
        assert_eq!(env.keybinds, configured_keybinds(InputMode::Locked));
        assert_eq!(env.default_mode, InputMode::Locked);
        assert!(
            matches!(&env.default_shell, Some(TerminalAction::RunCommand(command)) if command.command == std::path::Path::new("/usr/bin/true"))
        );
        assert_eq!(env.layout_dir, Some("updated-layouts".into()));
        assert_eq!(env.user_plugin_dir, Some("updated-plugins".into()));
    }
}

#[test]
fn reconfigure_during_initialization_reaches_each_client() {
    let w;
    {
        let mut test = TestBridge::new();
        w = test.witness();
        let id = PluginId::new(1);
        let first = ClientId::new(1);
        let second = ClientId::new(2);
        test.connect(&[first, second]);
        let context = test.peer_context(1, 1, "commands");
        let held = HeldLoad::start(&test, context);
        for (client, mode) in [(first, InputMode::Locked), (second, InputMode::Pane)] {
            test.bridge
                .reconfigure(
                    client,
                    Some(configured_keybinds(mode)),
                    Some(mode),
                    Some(TerminalAction::RunCommand(
                        yinz_types::input::command::RunCommand {
                            command: PathBuf::from("/usr/bin/true"),
                            ..Default::default()
                        },
                    )),
                    Some(PathBuf::from(format!("layouts-{client}"))),
                    Some(PathBuf::from(format!("plugins-{client}"))),
                )
                .unwrap();
        }
        // A later context must not overwrite the first loader's pending per-client updates.
        let later_context = test.peer_context(2, 1, "ready");
        held.finish().0.unwrap();
        for (client, mode) in [(first, InputMode::Locked), (second, InputMode::Pane)] {
            let plugin = test
                .bridge
                .plugin_map
                .lock()
                .unwrap()
                .get_running_plugin(id, Some(client))
                .unwrap();
            let plugin = plugin.lock().unwrap();
            let env = plugin.env();
            assert_eq!(env.default_mode, mode);
            assert_eq!(env.keybinds, configured_keybinds(mode));
            assert!(
                matches!(&env.default_shell, Some(TerminalAction::RunCommand(command)) if command.command == std::path::Path::new("/usr/bin/true"))
            );
            assert_eq!(
                env.layout_dir,
                Some(PathBuf::from(format!("layouts-{client}")))
            );
            assert_eq!(
                env.user_plugin_dir,
                Some(PathBuf::from(format!("plugins-{client}")))
            );
        }
        // New contexts use bridge defaults even when this client has an older retained snapshot.
        test.load(later_context).unwrap();
        let plugin = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .get_running_plugin(PluginId::new(2), Some(first))
            .unwrap();
        let plugin = plugin.lock().unwrap();
        assert_eq!(plugin.env().default_mode, InputMode::Locked);
        assert_eq!(
            plugin.env().layout_dir,
            Some(PathBuf::from(format!("layouts-{second}")))
        );
    }
    let r = w.snapshot();
    r.clean();
    r.id("disposer");
    r.id("slot:0");
    assert!(r.has("map dropped"));
    assert_eq!(
        r.events
            .iter()
            .filter(|e| matches!(e,rv::Event::Spawn(_,role,_) if role=="worker:test"))
            .count(),
        2
    );
}

#[test]
fn reconfigure_merges_partial_updates_and_clears_optional_settings() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let client = ClientId::new(1);
    let context = test.peer_context(1, 1, "ready");
    let held = HeldLoad::start(&test, context);
    test.bridge
        .reconfigure(
            client,
            Some(configured_keybinds(InputMode::Locked)),
            Some(InputMode::Locked),
            Some(TerminalAction::RunCommand(Default::default())),
            Some("layouts".into()),
            Some("plugins".into()),
        )
        .unwrap();
    test.bridge
        .reconfigure(client, None, None, None, None, None)
        .unwrap();
    held.finish().0.unwrap();
    let plugin = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(client))
        .unwrap();
    {
        let plugin = plugin.lock().unwrap();
        let env = plugin.env();
        assert_eq!(env.default_mode, InputMode::Locked);
        assert_eq!(env.keybinds, configured_keybinds(InputMode::Locked));
        assert!(env.default_shell.is_none());
        assert!(env.layout_dir.is_none());
        assert!(env.user_plugin_dir.is_none());
    }
    test.bridge
        .reconfigure(
            client,
            Some(Keybinds::default()),
            Some(InputMode::Normal),
            None,
            None,
            None,
        )
        .unwrap();
    test.settle(id);
    let plugin = plugin.lock().unwrap();
    assert_eq!(plugin.env().default_mode, InputMode::Normal);
    assert_eq!(plugin.env().keybinds, Keybinds::default());
}

#[test]
fn reconfigure_while_reload_is_queued_reaches_the_replacement() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let client = ClientId::new(1);
    test.bridge.add_client(client).unwrap();
    let context = test.peer_context(1, 1, "ready");
    test.load(context).unwrap();
    let release = test.hold_executor(id);
    test.bridge.reload_plugin_with_id(id).unwrap();
    test.bridge
        .reconfigure(
            client,
            Some(configured_keybinds(InputMode::Locked)),
            Some(InputMode::Locked),
            None,
            Some("reloaded-layouts".into()),
            None,
        )
        .unwrap();
    release.send(()).unwrap();
    test.finish_reload(id);
    let plugin = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(client))
        .unwrap();
    let plugin = plugin.lock().unwrap();
    assert_eq!(plugin.env().default_mode, InputMode::Locked);
    assert_eq!(
        plugin.env().keybinds,
        configured_keybinds(InputMode::Locked)
    );
    assert_eq!(plugin.env().layout_dir, Some("reloaded-layouts".into()));
}

#[test]
fn initial_load_after_owner_attachment_initializes_missing_peers_once() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let owner = ClientId::new(1);
    let peer = ClientId::new(2);
    test.connect(&[owner, peer]);
    let initial = test.peer_context(1, 1, "ready");
    let attachment = test.peer_context(1, 1, "ready");
    test.load(attachment).unwrap();
    let owner_instance = test.instance_id(id, owner);
    assert_eq!(test.bridge.all_plugin_ids(), [(id, owner)]);

    let mut peer_instances = Vec::new();
    for context in [initial, test.peer_context(1, 1, "ready")] {
        let done = yinz_test_support::Watched::new(None);
        let observed = done.clone();
        test.bridge.plugin_executor.execute_for_plugin_tagged(
            id,
            "initial load after attachment",
            false,
            move |senders, map, clients| {
                *observed.lock() =
                    Some(PluginLoader::new(context, senders, map, clients).start_plugin());
            },
        );
        done.wait_until(
            "initial load after attachment",
            rv::default_timeout(),
            |result| result.as_ref().map(|_| ()),
        );
        done.lock().take().unwrap().unwrap();

        let mut instances = test.bridge.all_plugin_ids();
        instances.sort();
        assert_eq!(instances, [(id, owner), (id, peer)]);
        assert_eq!(test.instance_id(id, owner), owner_instance);
        peer_instances.push(test.instance_id(id, peer));
    }
    assert_eq!(peer_instances[0], peer_instances[1]);
}

#[test]
fn attachment_during_initialization_loads_each_client_once_and_keeps_first_renders() {
    let mut test = TestBridge::new();
    test.bridge.add_client(ClientId::new(1)).unwrap();
    let context = test.peer_context(1, 1, "ready");
    let held = HeldLoad::start(&test, context);
    test.bridge.add_client(ClientId::new(2)).unwrap();
    let (loaded, runtimes) = held.finish();
    loaded.unwrap();
    assert_eq!(runtimes, 2);
    test.settle(PluginId::new(1));
    let ticks: Vec<_> = test
        .receiver::<PluginInstruction>()
        .try_iter()
        .filter_map(|(i, _)| match i {
            PluginInstruction::PluginTick(id, client, generation) => Some((id, client, generation)),
            _ => None,
        })
        .collect();
    // Only the two successful load callbacks produce ticks; this fixture has no timers or jobs.
    assert_eq!(
        ticks.len(),
        2,
        "attachment loaded an already cloned client again"
    );
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    for (id, _, generation) in ticks {
        test.bridge.plugin_tick(id, generation, shutdown.clone());
    }
    test.settle(PluginId::new(1));
    let mut rendered = frames_by_client(&mut test, PluginId::new(1));
    rendered.sort();
    assert_eq!(
        rendered,
        [
            (ClientId::new(1), "size ready".into()),
            (ClientId::new(2), "size ready".into())
        ]
    );
}

#[test]
fn disconnect_during_initialization_keeps_only_the_connected_clients_instance() {
    let mut test = TestBridge::new();
    test.bridge.add_client(ClientId::new(1)).unwrap();
    let context = test.peer_context(1, 1, "ready");
    let held = HeldLoad::start(&test, context);
    test.bridge.add_client(ClientId::new(2)).unwrap();
    test.bridge.remove_client(ClientId::new(1));
    assert!(test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .client_configurations
        .lock()
        .unwrap()
        .contains_key(&ClientId::new(1)));
    let (loaded, runtimes) = held.finish();
    loaded.unwrap();
    assert_eq!(
        runtimes, 1,
        "the disconnected client's worker survived initialization"
    );
    test.settle(PluginId::new(1));
    assert!(!test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .client_configurations
        .lock()
        .unwrap()
        .contains_key(&ClientId::new(1)));
    assert_eq!(
        test.bridge.all_plugin_ids(),
        [(PluginId::new(1), ClientId::new(2))]
    );
    initial_ticks(&test);
    test.settle(PluginId::new(1));
    assert_eq!(
        frames_by_client(&mut test, PluginId::new(1)),
        [(ClientId::new(2), "size ready".into())]
    );
}

#[test]
fn peer_cloning_skips_clients_disconnected_after_its_snapshot() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let owner = ClientId::new(1);
    let departed = ClientId::new(2);
    let remaining = ClientId::new(3);
    test.connect(&[owner, departed, remaining]);
    let context = test.peer_context(1, 1, "keys");
    let held = HeldLoad::start_with_hook(&test, context, |loader, hook| {
        loader.after_peer_snapshot = Some(hook);
    });
    test.bridge.remove_client(departed);
    let (loaded, runtimes) = held.finish();
    loaded.unwrap();
    assert_eq!(runtimes, 2, "the departed peer retained a runtime");
    test.settle(id);

    let mut instances = test.bridge.all_plugin_ids();
    instances.sort();
    assert_eq!(instances, [(id, owner), (id, remaining)]);
    let mut subscribed = Vec::new();
    for (instruction, _) in test.receiver::<PluginInstruction>().try_iter() {
        if let PluginInstruction::PluginSubscribedToEvents(plugin, client, events, ..) = instruction
            && plugin == id
            && events.contains(&EventType::InitialKeybinds)
        {
            subscribed.push(client);
        }
    }
    subscribed.sort();
    assert_eq!(
        subscribed,
        [owner, remaining],
        "only connected clients may issue the load hook's Subscribe command"
    );
}

#[test]
fn metadata_lookup_does_not_wait_for_a_running_guest() {
    let mut test = TestBridge::new();
    let context = test.peer_context(1, 1, "ready");
    test.load(context).unwrap();
    let directory = tempdir().unwrap();
    let moved = directory.path().canonicalize().unwrap();
    test.bridge
        .change_plugin_host_dir(moved.clone(), PluginId::new(1), ClientId::new(1), None)
        .unwrap();
    test.settle(PluginId::new(1));
    let mut map = test.bridge.plugin_map.lock().unwrap();
    let plugin = map.get_running_plugin(PluginId::new(1), None).unwrap();
    let running = plugin.lock().unwrap();
    running.resize.request(19, 81);
    let metadata = map.reload_metadata(PluginId::new(1)).unwrap();
    assert_eq!(metadata.size, (19, 81));
    assert_eq!(metadata.cwd, moved);
    map.retire_instances(PluginId::new(1));
    let retired = map.reload_metadata(PluginId::new(1)).unwrap();
    assert_eq!(retired.size, (19, 81));
    assert_eq!(retired.cwd, moved);
}

#[test]
fn reload_of_busy_plugin_keeps_the_changed_host_folder() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let client = ClientId::new(1);
    test.bridge.add_client(client).unwrap();
    let original = tempdir().unwrap();
    let moved = tempdir().unwrap();
    std::fs::write(original.path().join("marker"), "original").unwrap();
    std::fs::write(moved.path().join("marker"), "moved").unwrap();
    let mut context = test.peer_context(1, 1, "cwd");
    context.plugin_cwd = original.path().canonicalize().unwrap();
    test.load(context).unwrap();
    let moved_path = moved.path().canonicalize().unwrap();
    test.bridge
        .change_plugin_host_dir(moved_path.clone(), id, client, None)
        .unwrap();
    test.settle(id);
    let plugin = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, None)
        .unwrap();
    let running = plugin.lock().unwrap();
    test.bridge.reload_plugin_with_id(id).unwrap();
    drop(running);
    test.finish_reload(id);
    frames(&mut test, id);

    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    test.bridge
        .update_plugins(
            vec![(Some(id), Some(client), Event::ConfigWasWrittenToDisk)],
            shutdown,
        )
        .unwrap();
    test.settle(id);
    assert_eq!(frames(&mut test, id), ["size moved"]);
    assert_eq!(test.bridge.get_plugin_cwd(id, client), Some(moved_path));
    test.bridge.unload_plugin(id).unwrap();
    assert!(test.bridge.get_plugin_cwd(id, client).is_none());
}

#[test]
fn failed_load_disposes_workers_and_keeps_only_retry_metadata() {
    let mut test = TestBridge::new();
    let context = test.context(
        1,
        1,
        r#"
(yinz-register-workers (hash "worker" (lambda (name payload) #f)))
(define (load config) (error "fixture load failure"))
"#,
    );
    let held = HeldLoad::start(&test, context);
    let (loaded, runtimes) = held.finish();
    assert!(format!("{:#}", loaded.unwrap_err()).contains("fixture load failure"));
    assert!(test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .client_configurations
        .lock()
        .unwrap()
        .is_empty());
    assert_eq!(runtimes, 0);
    assert!(test.bridge.all_plugin_ids().is_empty());
    assert_eq!(
        test.bridge.plugin_map.lock().unwrap().plugin_ids(),
        [PluginId::new(1)]
    );
}

#[test]
fn permission_answer_keeps_events_cached_until_every_client_is_initialized() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let first = ClientId::new(1);
    let second = ClientId::new(2);
    test.connect(&[first, second]);
    let context = test.context(1, 1, SOURCE);
    test.load(context).unwrap();
    let context = test.context(1, 2, SOURCE);
    test.bridge.loading_plugins.insert((id, run_plugin()));
    let held = HeldLoad::start(&test, context);
    let instance = test.instance_id(id, first);
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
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
            vec![(Some(id), None, Event::ConfigWasWrittenToDisk)],
            shutdown.clone(),
        )
        .unwrap();
    let token = *test.bridge.permission_requests.keys().next().unwrap();
    test.bridge
        .answer_permissions(token, PermissionStatus::Denied, None, shutdown.clone())
        .unwrap();
    assert!(test.bridge.run_plugin_of_loading_plugin_id(id).is_some());
    assert_eq!(test.bridge.cached_events_for_pending_plugins[&id].len(), 1);
    assert!(test
        .bridge
        .plugin_ids_waiting_for_permission_request
        .contains(&id));
    assert!(test.bridge.permission_requests.contains_key(&token));
    held.finish().0.unwrap();
    test.bridge
        .request_permissions(
            id,
            test.instance_id(id, second),
            second,
            vec![PermissionType::RunCommands],
            shutdown.clone(),
        )
        .unwrap();
    test.bridge
        .apply_cached_events(vec![id], false, shutdown.clone())
        .unwrap();
    test.settle(id);
    assert!(test.bridge.run_plugin_of_loading_plugin_id(id).is_none());
    assert_eq!(test.bridge.cached_events_for_pending_plugins[&id].len(), 1);
    let answers: Vec<_> = test
        .receiver::<PluginInstruction>()
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::PermissionAnswer {
                request_id,
                status,
                cache_path,
            } => Some((request_id, status, cache_path)),
            _ => None,
        })
        .collect();
    assert_eq!(answers.len(), 1);
    for (request_id, status, cache_path) in answers {
        test.bridge
            .answer_permissions(request_id, status, cache_path, shutdown.clone())
            .unwrap();
    }
    test.settle(id);
    assert!(test.bridge.permission_requests.is_empty());
    let rendered = frames_by_client(&mut test, id);
    for client in [first, second] {
        assert!(
            rendered.contains(&(client, "size updated".into())),
            "{rendered:?}"
        );
    }
}

/// Starts a permission request while another client's initialization holds the plugin's
/// executor, so the bridge must defer any answer until that load finishes. With `cache`, the
/// request finds its permissions already granted there, as a previously accepted plugin does.
fn request_while_initializing(
    test: &mut TestBridge,
    cache: Option<&std::path::Path>,
    shutdown: &tokio::sync::mpsc::Sender<()>,
) -> (PluginId, HeldLoad) {
    let id = PluginId::new(1);
    let first = ClientId::new(1);
    test.connect(&[first, ClientId::new(2)]);
    let context = test.context(1, 1, SOURCE);
    test.load(context).unwrap();
    let context = test.context(1, 2, SOURCE);
    test.bridge.loading_plugins.insert((id, run_plugin()));
    let held = HeldLoad::start(test, context);
    let instance = test.instance_id(id, first);
    if let Some(cache) = cache {
        let run = test.bridge.run_plugin_of_plugin_id(id).unwrap();
        let location = test.bridge.loaded_plugin_identity(id, run).location;
        let mut granted = PermissionCache::from_path(cache.to_path_buf());
        granted.grant(location.to_string(), vec![PermissionType::RunCommands]);
        granted.write_to_file().unwrap();
    }
    crate::plugin_bridge::permission_requests::TEST_PERMISSION_CACHE
        .with(|path| *path.borrow_mut() = cache.map(std::path::Path::to_path_buf));
    let requested = test.bridge.request_permissions(
        id,
        instance,
        first,
        vec![PermissionType::RunCommands],
        shutdown.clone(),
    );
    crate::plugin_bridge::permission_requests::TEST_PERMISSION_CACHE
        .with(|path| *path.borrow_mut() = None);
    requested.unwrap();
    (id, held)
}

fn poll_update_readiness(test: &TestBridge) -> Option<Result<(), String>> {
    let (reply, receiver) = mpsc::channel();
    let mut readiness =
        crate::update_quiescence::Readiness::new("operation".into(), &test.bridge, reply);
    readiness
        .poll(&test.bridge)
        .then(|| receiver.recv_timeout(rv::default_timeout()).unwrap())
}

#[test]
fn update_readiness_waits_for_a_cached_permission_grant_deferred_by_initialization() {
    let mut test = TestBridge::new();
    let cache = test._dirs[0].path().join("permissions.kdl");
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    let (id, held) = request_while_initializing(&mut test, Some(&cache), &shutdown);
    assert!(
        !test
            .receiver::<ScreenInstruction>()
            .try_iter()
            .any(|(instruction, _)| matches!(
                instruction,
                ScreenInstruction::RequestPluginPermissions(..)
            )),
        "a cached grant needs no person"
    );
    // The cached grant is decided, but its delivery waits for initialization.
    assert_eq!(test.bridge.permission_requests.len(), 1);
    assert_eq!(
        poll_update_readiness(&test),
        None,
        "a decided permission answer is a load still in progress, not a repair"
    );
    held.finish().0.unwrap();
    test.bridge
        .apply_cached_events(vec![id], false, shutdown.clone())
        .unwrap();
    test.settle(id);
    assert_eq!(poll_update_readiness(&test), None);
    let answers: Vec<_> = test
        .receiver::<PluginInstruction>()
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::PermissionAnswer {
                request_id,
                status,
                cache_path,
            } => Some((request_id, status, cache_path)),
            _ => None,
        })
        .collect();
    assert_eq!(answers.len(), 1);
    for (request_id, status, cache_path) in answers {
        assert_eq!(status, PermissionStatus::Granted);
        test.bridge
            .answer_permissions(request_id, status, cache_path, shutdown.clone())
            .unwrap();
    }
    test.settle(id);
    assert!(test.bridge.permission_requests.is_empty());
    assert_eq!(poll_update_readiness(&test), Some(Ok(())));
}

#[test]
fn update_readiness_fails_promptly_while_initializing_for_a_permission_needing_a_person() {
    let mut test = TestBridge::new();
    let (shutdown, _) = tokio::sync::mpsc::channel(1);
    let (_, held) = request_while_initializing(&mut test, None, &shutdown);
    let error = poll_update_readiness(&test)
        .expect("a person's answer must not wait for the update deadline")
        .unwrap_err();
    assert!(error.contains("requires permissions"), "{error}");
    held.finish().0.unwrap();
}

#[test]
fn configuration_cache_retires_departed_and_headless_owners() {
    for attached in [false, true] {
        let mut test = TestBridge::new();
        for id in 1..=4 {
            let client = ClientId::new(id);
            let plugin = PluginId::new(id);
            if attached {
                test.bridge.add_client(client).unwrap();
            }
            let context = test.peer_context(id, id, "idle");
            test.load(context).unwrap();
            test.bridge.remove_client(client);
            test.settle(plugin);
            if attached {
                assert!(test
                    .bridge
                    .plugin_map
                    .lock()
                    .unwrap()
                    .client_configurations
                    .lock()
                    .unwrap()
                    .is_empty());
            } else {
                assert!(test
                    .bridge
                    .plugin_map
                    .lock()
                    .unwrap()
                    .client_configurations
                    .lock()
                    .unwrap()
                    .contains_key(&client));
            }
            test.bridge.unload_plugin(plugin).unwrap();
            assert!(test
                .bridge
                .plugin_map
                .lock()
                .unwrap()
                .client_configurations
                .lock()
                .unwrap()
                .is_empty());
        }
        test.bridge
            .reconfigure(ClientId::NONE, None, None, None, None, None)
            .unwrap();
        let map = test.bridge.plugin_map.lock().unwrap();
        let configurations = map.client_configurations.lock().unwrap();
        assert_eq!(
            configurations.keys().copied().collect::<Vec<_>>(),
            [ClientId::NONE]
        );
    }
}

#[test]
fn unused_loading_context_clones_release_their_configuration() {
    let mut test = TestBridge::new();
    let context = test.peer_context(1, 1, "idle");
    let cloned = context.clone();
    let overlapping = test.peer_context(2, 1, "idle");
    drop(context);
    drop(overlapping);
    assert!(test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .client_configurations
        .lock()
        .unwrap()
        .contains_key(&ClientId::new(1)));
    drop(cloned);
    assert!(test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .client_configurations
        .lock()
        .unwrap()
        .is_empty());
}

#[test]
fn disconnected_shared_initializer_keeps_configuration_until_unloaded() {
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    let id = PluginId::new(1);
    test.bridge.add_client(client).unwrap();
    let mut context = test.peer_context(1, 1, "ready");
    context
        .plugin_config
        .initial_userspace_configuration
        .insert("shared", "true");
    test.bridge.shared_plugin_ids.insert(id);
    let held = HeldLoad::start(&test, context);
    test.bridge.remove_client(client);
    test.bridge
        .reconfigure(
            ClientId::NONE,
            Some(configured_keybinds(InputMode::Locked)),
            Some(InputMode::Locked),
            None,
            None,
            None,
        )
        .unwrap();
    held.finish().0.unwrap();
    let plugin = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(client))
        .unwrap();
    assert_eq!(
        plugin.lock().unwrap().env().keybinds,
        configured_keybinds(InputMode::Locked)
    );
    test.bridge.unload_plugin(id).unwrap();
    assert!(test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .client_configurations
        .lock()
        .unwrap()
        .keys()
        .all(|id| *id == ClientId::NONE));
}

#[test]
fn disposed_instances_keep_retry_metadata_without_retaining_configuration() {
    let mut test = TestBridge::new();
    let client = ClientId::new(5);
    for id in [1, 2] {
        let context = test.peer_context(id, client.get(), "idle");
        test.load(context).unwrap();
    }
    for id in [1, 2] {
        let plugin = PluginId::new(id);
        let instance = test.instance_id(plugin, client);
        test.bridge
            .plugin_failed(
                plugin,
                None,
                None,
                Some(instance),
                "fixture failure".into(),
                false,
            )
            .unwrap();
        test.settle(plugin);
        test.pipe_outcomes();
        assert_eq!(
            test.bridge
                .plugin_map
                .lock()
                .unwrap()
                .client_configurations
                .lock()
                .unwrap()
                .contains_key(&client),
            id == 1,
            "a healthy peer still needs the configuration"
        );
    }
    assert_eq!(
        test.bridge.plugin_map.lock().unwrap().plugin_ids(),
        vec![PluginId::new(1), PluginId::new(2)]
    );
    test.bridge
        .reconfigure(
            ClientId::NONE,
            None,
            Some(InputMode::Locked),
            None,
            None,
            None,
        )
        .unwrap();
    assert!(test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .client_configurations
        .lock()
        .unwrap()
        .keys()
        .all(|id| *id == ClientId::NONE));
    test.bridge.reload_plugin_with_id(PluginId::new(1)).unwrap();
    test.finish_reload(PluginId::new(1));
    let plugin = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(PluginId::new(1), Some(client))
        .unwrap();
    assert!(!plugin.lock().unwrap().is_disposed());
    assert_eq!(plugin.lock().unwrap().env().default_mode, InputMode::Locked);
    for id in [1, 2] {
        test.bridge.unload_plugin(PluginId::new(id)).unwrap();
    }
}

/// A client attaching to a running plugin gets an instance that reads the entry file again.
/// When the file's declaration changed since the plugin was loaded, the plugin's surface no
/// longer matches it, and the instance is refused with that cause rather than with the error for
/// a declaration that is not written literally.
#[test]
fn an_attaching_instance_names_an_entry_declaration_changed_since_the_load() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let loaded = test.context(1, 1, SOURCE);
    test.load(loaded).unwrap();
    let path = test._dirs[0].path().join("1.scm");
    let attach = |test: &TestBridge, client: u32| {
        let config = PluginConfig::from_run_plugin(&RunPlugin {
            location: RunPluginLocation::File(path.clone()),
            ..Default::default()
        })
        .unwrap();
        let mut context = LoadingContext::new(
            &test.bridge,
            None,
            config,
            id,
            ClientId::new(client),
            None,
            Size { rows: 5, cols: 20 },
        )
        .unwrap();
        context.plugin_own_cache_dir = test._dirs[0].path().join("cache-1");
        context
    };

    // The author deletes the declaration and does not reload.
    std::fs::write(&path, SOURCE.replace("(yinz-declare-pane)", "")).unwrap();
    let error = test.load(attach(&test, 2)).unwrap_err();
    assert!(
        format!("{error:#}").contains(
            "the entry file's pane declaration changed since the plugin was loaded (loaded with \
             a pane, the file now declares no pane); reload the plugin to apply it"
        ),
        "{error:#}"
    );

    // A syntax error before the declaration: what the file declares is unknown, and the
    // instance names the syntax error rather than a changed declaration.
    std::fs::write(
        &path,
        SOURCE.replace(
            "(yinz-declare-pane)",
            "(define pattern \"\\d\")\n(yinz-declare-pane)",
        ),
    )
    .unwrap();
    let error = format!("{:#}", test.load(attach(&test, 2)).unwrap_err());
    assert!(
        !error.contains("pane declaration changed") && error.contains("invalid escape"),
        "{error}"
    );

    // Other edits leave the declaration alone: the instance runs the file as it is now.
    std::fs::write(&path, SOURCE.replace("\"ready\"", "\"edited\"")).unwrap();
    test.load(attach(&test, 3)).unwrap();
    test.settle(id);
    initial_ticks(&test);
    test.settle(id);
    let rendered = frames_by_client(&mut test, id);
    assert!(
        rendered.contains(&(ClientId::new(3), "size edited".into())),
        "{rendered:?}"
    );
}

fn source_lock_blocked(directory: &std::path::Path) -> bool {
    match std::fs::File::open(directory).unwrap().try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => true,
        Ok(()) => false,
        Err(error) => panic!("cannot check publication lock: {error}"),
    }
}

fn write_generation(tree: &std::path::Path, name: &str, marker: &str) {
    let declaration = if name == "headless.scm" {
        ""
    } else {
        "(yinz-declare-pane)"
    };
    std::fs::create_dir_all(tree).unwrap();
    std::fs::write(
        tree.join("value.scm"),
        format!(r#"(provide dependency) (define dependency "dep-{marker}")"#),
    )
    .unwrap();
    std::fs::write(
        tree.join(name),
        format!(
            r#"
        {declaration}
        (require "./value.scm")
        (define label (string-append "entry-{marker}/" dependency "/" (yinz-plugin-location)))
        (define parent-label (string-append "parent/" label))
        (define worker-label (string-append "worker/" label))
        (yinz-register-workers (hash "probe" (lambda (name payload) worker-label)))
        (define (render rows cols) parent-label)
    "#
        ),
    )
    .unwrap();
}

#[test]
fn manifest_bridge_symlinked_plugins_directory_loads_and_attaches() {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let tree = root.join("local");
    std::fs::create_dir(&tree).unwrap();
    let entry = yinz_test_support::stage_sdk_peer(&tree, "ready", "pane").join("plugin.kdl");
    std::os::unix::fs::symlink(&tree, root.join("plugins")).unwrap();
    let mut test = TestBridge::new();
    test.bridge.user_plugin_dir = Some(root.join("plugins"));
    let run = yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(
        "file:ready/plugin.kdl",
        Some(root),
    )
    .unwrap();
    let id = PluginId::new(1);
    for client in [1, 2] {
        let config = test.bridge.select_plugin(&run).unwrap();
        assert_eq!(config.local_manifest().unwrap().identity(), entry);
        let context = test.selected_context(1, ClientId::new(client), config, true);
        test.load(context).unwrap();
        let map = test.bridge.plugin_map.lock().unwrap();
        assert!(map.contains(id, ClientId::new(client)));
        let source = map
            .reload_metadata(id)
            .unwrap()
            .resolved_source_path
            .unwrap();
        assert_eq!(
            source,
            dir.path()
                .canonicalize()
                .unwrap()
                .join("plugins/ready/plugin.kdl")
        );
        assert_eq!(source.canonicalize().unwrap(), entry);
    }
    test.bridge.unload_plugin(id).unwrap();
}

#[test]
#[cfg(unix)]
fn ordinary_fallback_through_symlinked_plugins_directory_loads_and_attaches() {
    use std::fs;

    let mut test = TestBridge::new();
    let _generation =
        yinz_runtime::builtin_generation::pin_session_generation(&test.bridge.yinz_data_dir)
            .unwrap();
    let dir = tempdir().unwrap();
    let config_dir = dir.path().canonicalize().unwrap();
    let scripts = config_dir.join("local-scripts");
    let tree = scripts.join("builtins");
    fs::create_dir_all(&tree).unwrap();
    std::os::unix::fs::symlink(&scripts, config_dir.join("plugins")).unwrap();
    test.bridge.user_plugin_dir = Some(config_dir.join("plugins"));
    let entry = tree.join("probe.scm");
    fs::write(tree.join("value.scm"), "(provide value) (define value 42)").unwrap();
    let source = format!(
        r#"(yinz-declare-pane)
           (require "./value.scm")
           (unless (and (= value 42) (equal? (yinz-plugin-location) "{}"))
             (error "wrong fallback source"))"#,
        Url::from_file_path(&entry).unwrap()
    );
    fs::write(&entry, &source).unwrap();

    let run = yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(
        "file:builtins/probe.scm",
        Some(config_dir.clone()),
    )
    .unwrap();
    let config = PluginConfig::from_run_plugin(&run).unwrap();
    assert_eq!(
        config.location,
        RunPluginLocation::File(config_dir.join("builtins/probe.scm"))
    );
    let id = PluginId::new(1);
    test.bridge.cancel_token(id);
    test.bridge.plugin_executor.register_plugin(id);
    test.bridge.panes.lock().unwrap().request(id, 0, shown());
    for client in [1, 2] {
        let mut context = LoadingContext::new(
            &test.bridge,
            None,
            config.clone(),
            id,
            ClientId::new(client),
            None,
            Size { rows: 5, cols: 20 },
        )
        .unwrap();
        context.plugin_own_cache_dir = config_dir.join("cache");
        if client == 1 {
            context.pane_ticket = Some(PaneTicket {
                load_id: 0,
                reload: false,
            });
            assert!(context.declare_pane(&test.bridge.senders).unwrap());
            assert_eq!(context.prefetched_declaration, Some(true));
            let prefetched = context.prefetched_source.as_ref().unwrap();
            let selected = crate::steel::preparation::ScriptSource {
                path: prefetched.path.clone(),
                source: prefetched.source.clone().unwrap(),
                guard: prefetched.guard.clone(),
            };
            assert_eq!(selected.path, entry);
            assert_eq!(&*selected.source, source);
            assert!(!source_lock_blocked(&scripts));
        }
        test.load(context).unwrap();
        let map = test.bridge.plugin_map.lock().unwrap();
        assert!(map.contains(id, ClientId::new(client)));
        let metadata = map.reload_metadata(id).unwrap();
        assert_eq!(metadata.resolved_source_path.as_ref(), Some(&entry));
        assert_eq!(
            metadata.data_owner,
            yinz_runtime::plugin_location::location_url(&config.location)
        );
    }
    test.bridge.unload_plugin(id).unwrap();
}

#[test]
fn retained_alias_keeps_cached_permissions_and_absolute_reload_identity() {
    use std::fs;

    let data = tempdir().unwrap();
    let cwd = data.path().canonicalize().unwrap();
    let plugins = cwd.join("plugins");
    let tree = plugins.join("builtins");
    let entry = tree.join("probe.scm");
    let install = |marker: &str| {
        fs::create_dir_all(&tree).unwrap();
        fs::write(
            tree.join("value.scm"),
            format!(r#"(provide dependency) (define dependency "dep-{marker}")"#),
        )
        .unwrap();
        fs::write(
            &entry,
            format!(
                r#"(yinz-declare-pane)
                   (require "./value.scm")
                   (define (load config)
                     (yinz-command (hash "RequestPluginPermissions" '("ReadFiles"))))
                   (define (render rows cols)
                     (string-append "size entry-{marker}/" dependency ";"))"#
            ),
        )
        .unwrap();
    };
    install("old");
    let _generation = yinz_runtime::builtin_generation::pin_session_generation(&cwd).unwrap();
    let alias = cwd.join("scripts");
    std::os::unix::fs::symlink(&tree, &alias).unwrap();
    let mut test = TestBridge::new();
    test.bridge.yinz_data_dir = cwd.clone();
    test.bridge.yinz_cwd = cwd.clone();
    test.bridge.user_plugin_dir = Some(alias);
    let absolute = RunPlugin {
        location: RunPluginLocation::File(entry.clone()),
        ..Default::default()
    };
    let mut cache = PermissionCache::from_path(test.bridge.permission_cache_path(None).unwrap());
    cache.grant(
        absolute.location.to_string(),
        vec![PermissionType::ReadFiles],
    );
    cache.write_to_file().unwrap();
    // The first lookup through the alias happens after the old tree is gone.
    {
        let publisher = fs::File::open(&plugins).unwrap();
        publisher.try_lock().unwrap();
        let backup = plugins.join("previous");
        fs::rename(&tree, &backup).unwrap();
        install("new");
        fs::remove_dir_all(backup).unwrap();
    }

    let run = yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(
        "file:probe.scm",
        Some(cwd.clone()),
    )
    .unwrap();
    assert_eq!(run.location, RunPluginLocation::File(cwd.join("probe.scm")));
    let client = ClientId::new(1);
    test.connect(&[client]);
    let (id, _) = test
        .bridge
        .load_plugin(
            &Some(run.clone()),
            None,
            Size { rows: 5, cols: 80 },
            None,
            false,
            Some(client),
            shown(),
        )
        .unwrap();
    let check_load = |test: &mut TestBridge| {
        test.finish_reload(id);
        let instance = test.instance_id(id, client);
        // The command reads cached grants synchronously during load. The bridge
        // then checks the same identity before deciding whether to prompt.
        let host = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .permission_instance(id, instance)
            .unwrap()
            .host;
        assert_eq!(host.location, run.location);
        assert_eq!(
            host.permissions(),
            Some(HashSet::from([PermissionType::ReadFiles]))
        );
        assert_eq!(host.resolved_source_path.as_ref(), Some(&entry));
        let permissions = test
            .receiver::<PluginInstruction>()
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::RequestPermissions {
                    instance_id,
                    permissions,
                    ..
                } if instance_id == instance => Some(permissions),
                _ => None,
            })
            .unwrap();
        let (shutdown, _) = tokio::sync::mpsc::channel(1);
        test.bridge
            .request_permissions(id, instance, client, permissions, shutdown)
            .unwrap();
        assert!(test.bridge.permission_requests.is_empty());
        test.wait_for_executor(id);
        let rendered = frames(test, id);
        assert!(
            rendered
                .iter()
                .any(|frame| frame == "size entry-old/dep-old"),
            "{rendered:?}"
        );
        instance
    };
    let first = check_load(&mut test);
    test.bridge.reload_plugin(&absolute).unwrap();
    assert_ne!(check_load(&mut test), first);
    assert_eq!(test.bridge.all_plugin_ids(), [(id, client)]);
    test.bridge.unload_plugin(id).unwrap();
}

#[test]
fn prefetched_entry_and_guard_cover_parent_and_named_worker_eval() {
    check_guard(
        [
            "headless",
            "user",
            "alias",
            "site",
            "publish",
            "attachment",
            "failure",
            "cancel",
        ],
        false,
    );
}

#[test]
fn actor_call_stationary_guard() {
    check_guard(["user", "failure", "cancel"], true);
}

fn check_guard(cases: impl IntoIterator<Item = &'static str>, stationary: bool) {
    use crate::plugin_process::source_observation::{observe, Phase};
    use std::fs;
    use yinz_test_support::default_timeout;

    for case in cases {
        let mut test = TestBridge::new();
        let data = tempdir().unwrap();
        let data_dir = data.path().canonicalize().unwrap();
        let plugins = data_dir.join("plugins");
        let tree = plugins.join("builtins");
        let name = if case == "headless" {
            "headless.scm"
        } else {
            "probe.scm"
        };
        let entry = tree.join(name);
        write_generation(&tree, name, "old");
        if case == "attachment" {
            fs::write(&entry, SOURCE).unwrap();
        }
        if case == "failure" {
            fs::write(
                &entry,
                r#"(yinz-declare-pane) (error "failed initialization")"#,
            )
            .unwrap();
        }
        let run = yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(
            if case == "headless" {
                "file:headless.scm"
            } else {
                "file:probe.scm"
            },
            Some(data_dir.clone()),
        )
        .unwrap();
        let config = PluginConfig::from_run_plugin(&run).unwrap();
        let owner = yinz_runtime::plugin_location::location_url(&config.location);
        if case != "headless" {
            assert_eq!(
                config.location,
                RunPluginLocation::File(data_dir.join(name))
            );
            assert!(!config.path.exists());
        }
        let id = PluginId::new(1);
        test.bridge.cancel_token(id);
        test.bridge.plugin_executor.register_plugin(id);
        let make_context = |client| {
            let mut context = LoadingContext::new(
                &test.bridge,
                None,
                config.clone(),
                id,
                ClientId::new(client),
                None,
                Size { rows: 5, cols: 20 },
            )
            .unwrap();
            context.steel_fixture = Some(std::env::var_os("YINZ_STEEL_HISTORY").unwrap().into());
            context.plugin_own_cache_dir = data_dir.join("cache");
            context.yinz_data_dir = data_dir.clone();
            context.user_plugin_dir = Some(tree.clone());
            context.site_plugin_dir = None;
            context
        };
        let mut context = make_context(1);
        test.bridge.panes.lock().unwrap().request(id, 0, shown());
        context.pane_ticket = Some(PaneTicket {
            load_id: 0,
            reload: false,
        });
        if case == "alias" {
            let alias = data_dir.join("alias");
            std::os::unix::fs::symlink(&tree, &alias).unwrap();
            context.user_plugin_dir = Some(alias);
        }
        if case == "site" {
            context.user_plugin_dir = Some(data_dir.join("missing"));
            context.site_plugin_dir = Some(tree.clone());
        }
        if case == "publish" {
            let tree = tree.clone();
            let plugins = plugins.clone();
            crate::steel::preparation::BEFORE_SOURCE_LOCK.with(|hook| {
                hook.replace(Some(Box::new(move || {
                    let publisher = fs::File::open(&plugins).unwrap();
                    publisher.try_lock().unwrap();
                    fs::rename(&tree, plugins.join("previous")).unwrap();
                    write_generation(&tree, name, "new");
                })))
            });
        }
        assert!(context.declare_pane(&test.bridge.senders).unwrap());
        assert_eq!(context.prefetched_declaration, Some(case != "headless"));
        assert_eq!(context.prefetched_source.as_ref().unwrap().path, entry);
        assert_eq!(context.data_owner, owner);
        assert_eq!(context.plugin_config.location, config.location);
        assert!(source_lock_blocked(&plugins), "{case} after prefetch");

        if case == "attachment" {
            // Establish an actual first client, then attach without reusing its prefetch.
            test.load(context).unwrap();
            context = make_context(2);
            assert!(context.prefetched_source.is_none());
            write_generation(&tree, name, "new");
        } else if !stationary {
            fs::write(&entry, r#"(error "reread the entry")"#).unwrap();
        }

        let (release, gate) = mpsc::sync_channel(1);
        let gate = Mutex::new(gate);
        let (send, events) = mpsc::channel();
        let first = std::sync::OnceLock::new();
        let cancel = context.cancel.clone();
        let observed = plugins.clone();
        let _watch = observe(&entry, move |generation, phase| {
            let parent = *first.get_or_init(|| generation) == generation;
            let locked = source_lock_blocked(&observed);
            let (stage, value) = match phase {
                Phase::Ready(_) => {
                    if !parent {
                        // The loader must be gone before this worker even begins Eval.
                        if gate
                            .lock()
                            .unwrap()
                            .recv_timeout(default_timeout())
                            .is_err()
                        {
                            return;
                        }
                        let _ = send.send((
                            generation,
                            "named ready",
                            locked && source_lock_blocked(&observed),
                            None,
                        ));
                        return;
                    }
                    if case == "cancel" {
                        cancel.store(true, Ordering::Release);
                    }
                    ("ready", None)
                },
                Phase::Evaluated(runtime) => {
                    let key = if parent {
                        "parent-label"
                    } else {
                        "worker-label"
                    };
                    (
                        "evaluated",
                        Some(runtime.value(key).unwrap().result.unwrap()),
                    )
                },
                Phase::Released => ("released", None),
            };
            let _ = send.send((generation, stage, locked, value));
        });
        let result = test.load(context);
        let _ = release.try_send(());
        let next = || events.recv_timeout(default_timeout()).unwrap();
        let (parent, phase, locked, _) = next();
        assert_eq!((phase, locked), ("ready", true), "{case}");
        if matches!(case, "failure" | "cancel") {
            let expected = if case == "failure" {
                "failed initialization"
            } else {
                crate::plugin_map::CANCELLED_BY_HOST
            };
            let error = result.unwrap_err();
            assert!(format!("{error:#}").contains(expected), "{error:#}");
            assert!(test.bridge.all_plugin_ids().is_empty());
            assert_eq!(executor_runtime_count(&test, id), 0);
        } else {
            result.unwrap();
            let marker = if matches!(case, "publish" | "attachment") {
                "new"
            } else {
                "old"
            };
            let url = Url::from_file_path(&entry).unwrap();
            let value = |role| {
                Some(serde_json::json!(format!(
                    "{role}/entry-{marker}/dep-{marker}/{url}"
                )))
            };
            assert_eq!(
                next(),
                (parent, "evaluated", true, value("parent")),
                "{case}"
            );
            let (worker, phase, locked, _) = next();
            assert_ne!(worker, parent);
            assert_eq!((phase, locked), ("named ready", true), "{case}");
            assert_eq!(
                next(),
                (worker, "evaluated", true, value("worker")),
                "{case}"
            );
            assert_eq!(next(), (worker, "released", false, None), "{case}");
            let metadata = test
                .bridge
                .plugin_map
                .lock()
                .unwrap()
                .reload_metadata(id)
                .unwrap();
            assert_eq!(metadata.data_owner, owner);
            assert_eq!(metadata.config.location, config.location);
            assert_eq!(metadata.resolved_source_path, Some(entry));
        }
        fs::File::open(&plugins).unwrap().try_lock().unwrap();
        test.bridge.unload_plugin(id).unwrap();
    }
}

fn executor_runtime_count(test: &TestBridge, id: PluginId) -> usize {
    let (send, receive) = mpsc::channel();
    test.bridge
        .plugin_executor
        .execute_for_plugin(id, move |_, _, _| {
            send.send(crate::plugin_process::runtime_count()).unwrap();
        });
    receive
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
}

#[test]
fn loader_reports_root_setup_and_import_failures_separately() {
    use std::fs;
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    for setup in [true, false] {
        let dir = tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("plugin");
        fs::create_dir(&root).unwrap();
        let path = root.join("entry.scm");
        fs::write(
            &path,
            r#"(require "./nested.scm") (error "guest body ran")"#,
        )
        .unwrap();
        fs::write(root.join("nested.scm"), r#"(require "./bad.txt")"#).unwrap();
        let id = PluginId::new(test.bridge.next_plugin_id);
        test.bridge.plugin_executor.register_plugin(id);
        let release = test.hold_executor(id);
        let run = RunPlugin {
            location: RunPluginLocation::File(path.clone()),
            ..Default::default()
        };
        let queued = test.bridge.load_plugin(
            &Some(run),
            None,
            Size::default(),
            None,
            false,
            Some(client),
            shown(),
        );
        // Non-repository loads prefetch synchronously before queuing on this executor.
        let removed = if setup {
            fs::remove_dir_all(&root)
        } else {
            Ok(())
        };
        release.send(()).unwrap();
        removed.unwrap();
        assert_eq!(queued.unwrap(), (id, client));
        let instructions = test.receiver::<PluginInstruction>();
        let deadline = Instant::now() + yinz_test_support::default_timeout();
        let (load_id, error) = loop {
            let (instruction, _) = instructions
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if let PluginInstruction::PluginFailed {
                plugin_id,
                load_id,
                generation: None,
                instance_id: None,
                loading_client: Some(owner),
                error,
                failed_to_load: true,
            } = instruction
            {
                assert_eq!((plugin_id, owner), (id, client));
                break (load_id, error);
            }
        };
        assert!(load_id.is_some());
        assert_eq!(executor_runtime_count(&test, id), 0);
        let startup = format!("failed to start the script plugin at '{}'", path.display());
        let diagnostic = |s: &str| {
            s.split("\nStack backtrace:")
                .next()
                .unwrap()
                .trim_end()
                .to_owned()
        };
        let message = diagnostic(&error);
        assert_eq!(message.matches(&startup).count(), 1, "{message}");
        assert!(!message.contains("guest body ran"));
        if setup {
            let previous = yinz_steel::modules::SourceRoot::file(&path, None)
                .err()
                .unwrap()
                .context(startup);
            assert_eq!(message, diagnostic(&format!("{previous:?}")));
            assert!(message.contains("resolve plugin source root"));
            assert!(!message.contains("evaluating Steel plugin"));
        } else {
            assert_eq!(
                message.matches("evaluating Steel plugin").count(),
                1,
                "{message}"
            );
            assert!(message.contains(r#"resolve "./bad.txt" from yinz-module:nested.scm: module path needs an explicit .scm, .ss or .sld extension"#), "{message}");
        }
        test.bridge
            .plugin_failed(id, load_id, None, None, error, true)
            .unwrap();
        test.wait_for_executor(id);
        assert!(test.bridge.loading_plugins.is_empty());
        assert!(test.bridge.all_plugin_ids().is_empty());
    }
    let healthy = test.context(100, 1, SOURCE);
    test.load(healthy).unwrap();
    assert_eq!(test.bridge.all_plugin_ids(), [(PluginId::new(100), client)]);
    test.bridge.unload_plugin(PluginId::new(100)).unwrap();
}

// One real loader and its pinned executor per case. The trace observes three
// independent boundaries: host callbacks, staged requests and guest commands.
mod description {
    use super::*;
    use crate::plugin_process::{
        describe_observation::{self, Event as Report},
        source_observation,
    };
    use serde_json::json;
    use std::time::Instant;
    use yinz_steel::worker::Observation as Wire;
    use yinz_test_support::Watched;
    use Report::*;

    pub(super) const LITERAL: &str = "(yinz-declare-pane)";
    pub(super) const HIDDEN: &str = "(begin (yinz-declare-pane))";
    pub(super) const NORMAL: &str = "(original cfg)";
    pub(super) const EMPTY: &str = "'()";
    pub(super) const LIMIT: &str =
        "result exceeds worker transport limit: serialize Steel worker frame: Steel worker frame exceeds 96 MiB";

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(super) enum Exit {
        Success,
        NoScan,
        Mismatch,
        PaneError,
        NamesError,
        Roster,
        BeforePane,
        BeforeHeadless,
        AfterPane,
        DuringPane,
        DuringNames,
        Cancel,
    }
    use Exit::*;

    struct Capture(Mutex<Vec<String>>);
    static LOG: Capture = Capture(Mutex::new(Vec::new()));
    impl log::Log for Capture {
        fn enabled(&self, _: &log::Metadata<'_>) -> bool {
            true
        }
        fn log(&self, r: &log::Record<'_>) {
            let line = r.args().to_string();
            if line.starts_with("[plugin-source:") {
                self.0.lock().unwrap().push(line);
            }
        }
        fn flush(&self) {}
    }

    #[derive(Debug, Clone, PartialEq)]
    enum Step {
        Host(Report, bool),
        Transport(Wire),
        Line(String),
    }

    struct Trace {
        origin: Instant,
        seconds: u64,
        timed: bool,
        names: bool,
        records: Vec<(u64, u64, Step)>,
    }

    impl Trace {
        fn push(&mut self, g: u64, step: Step) {
            self.records.push((g, self.seconds, step));
        }
        fn host(&mut self, g: u64, active: bool, event: Report) {
            if event == Published {
                for line in std::mem::take(&mut *LOG.0.lock().unwrap()) {
                    self.push(g, Step::Line(line));
                }
            }
            if self.timed {
                match event {
                    Names => self.names = true,
                    Inactive if self.names => self.timed = false,
                    _ => (),
                }
            }
            self.push(g, Step::Host(event.clone(), active));
            if self.timed {
                self.seconds += match event {
                    Finish(_) if !self.names => 17,
                    Comparing(..) => 11,
                    Matched => 12,
                    Command(_) if self.names => 4,
                    _ => 0,
                };
            }
        }

        fn wire(&mut self, g: u64, event: Wire) -> Instant {
            use Wire::*;
            // Even a missing reply must eventually expire in real time.
            if self.timed && self.origin.elapsed() >= Duration::from_secs(30) {
                return self.origin + Duration::from_secs(120);
            }
            if !self.timed {
                if matches!(event, Stage(..) | Validated) {
                    self.push(g, Step::Transport(event));
                }
                return Instant::now();
            }
            if !matches!(event, Now | Read | Blocked) {
                self.push(g, Step::Transport(event));
            }
            self.seconds += match event {
                Stage("Call", _) => 7,
                Stage("HostReply", _) if self.names => 1,
                // Receipt of the marker is the first read of the pane call.
                Receive(_) if !self.names && self.seconds == 7 => 3,
                _ => 0,
            };
            self.origin + Duration::from_secs(self.seconds)
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        fn verify_clock(&self, g: u64, tag: &str) {
            use Step::*;
            use Wire::*;
            let at = |s| self.origin + Duration::from_secs(s);
            let mut actual = vec![];
            let mut checked = vec![];
            for (generation, s, step) in &self.records {
                assert_eq!(*generation, g);
                match step {
                    Transport(Time(t, d)) => {
                        assert_eq!(*t, at(*s));
                        assert_eq!(
                            *d,
                            at(match *s {
                                7 | 10 => 30,
                                57 => 80,
                                62 => 84,
                                _ => panic!("unexpected transfer at {s}"),
                            })
                        );
                        checked.push(*s);
                        continue;
                    },
                    Transport(Send(_)) if actual.last() == Some(&(*s, step.clone())) => continue,
                    _ => (),
                }
                actual.push((*s, step.clone()));
                if *step == Host(Inactive, false) && *s == 62 {
                    break;
                }
            }
            for t in [7, 10, 57, 62] {
                assert!(checked.contains(&t));
            }
            let marker = |s: &str| Host(Command(format!("describe-{s}")), true);
            let line = |s: &str| Line(format!("{tag}{s}"));
            assert_eq!(
                actual,
                [
                    (0, Host(Initialized, false)),
                    (0, Host(Describe(json!({"mode":"test"})), true)),
                    (0, Transport(Budget(at(0), at(30)))),
                    (0, Transport(Stage("Call", "Describe"))),
                    (7, Transport(Encoded)),
                    (7, Transport(Send(at(30)))),
                    (7, Transport(Receive(at(30)))),
                    (10, Transport(HostStart(at(10)))),
                    (10, marker("pane")),
                    (10, Transport(HostEnd(at(10)))),
                    (10, Transport(Stage("HostReply", "other"))),
                    (10, Transport(Encoded)),
                    (10, Transport(Send(at(30)))),
                    (10, Transport(Receive(at(30)))),
                    (10, Transport(Validated)),
                    (10, Host(Finish(true), true)),
                    (27, line("pane")),
                    (27, line("P")),
                    (27, Host(Published, true)),
                    (27, Host(Inactive, false)),
                    (27, Host(Comparing(true, true), false)),
                    (38, Host(Matched, false)),
                    (50, Host(Names, true)),
                    (50, Transport(Budget(at(50), at(80)))),
                    (50, Transport(Stage("Call", "DescribeNames"))),
                    (57, Transport(Encoded)),
                    (57, Transport(Send(at(80)))),
                    (57, Transport(Receive(at(80)))),
                    (57, Transport(HostStart(at(57)))),
                    (57, marker("names")),
                    (61, Transport(HostEnd(at(61)))),
                    (61, Transport(Stage("HostReply", "other"))),
                    (62, Transport(Encoded)),
                    (62, Transport(Send(at(84)))),
                    (62, Transport(Receive(at(84)))),
                    (62, Transport(Validated)),
                    (62, Host(Finish(true), true)),
                    (62, line("names")),
                    (62, line("N")),
                    (62, Host(Published, true)),
                    (62, Host(Inactive, false))
                ]
            );
        }
    }

    pub(super) fn source(declaration: &str, pane: &str, names: &str, exit: Exit) -> String {
        let hold = |stage| {
            if stage == exit {
                r#"(marker "describe-hold")"#
            } else {
                ""
            }
        };
        let seal = if exit == NoScan { "" } else { "(check-sealed)" };
        format!(
            r#"
        {declaration}
        (define original yinz-pane-declared?)
        (define (marker name)
            (define failure (with-handler (lambda (e) (error-object-message e)) (yinz-command name)))
            (unless (equal? failure "host commands are unavailable during module initialization")
              (error "unexpected authority" failure)))
        (define (check-sealed)
          (unless (string-contains? (with-handler (lambda (e) (error-object-message e)) (yinz-declare-pane))
                   "yinz-declare-pane must be a top-level form of the plugin's entry file")
            (error "unsealed")))
        (set! yinz-pane-declared? (lambda (cfg)
            (marker "describe-pane") {pane_hold}
            (display "pane") (yinz-raw-display "P" yinz-log-port) {pane}))
        (set! yinz-worker-names (lambda ()
            (marker "describe-names") {names_hold} {seal}
            (display "names") (yinz-raw-display "N" yinz-log-port) {names}))
        (define (load config) {seal} (yinz-command (hash "Subscribe" '("ConfigWasWrittenToDisk"))))
        (define (render rows columns) "size ready;")
        "#,
            pane_hold = hold(DuringPane),
            names_hold = hold(DuringNames)
        )
    }

    pub(super) fn prepare(
        test: &mut TestBridge,
        source: &str,
        scan: Option<bool>,
    ) -> LoadingContext {
        let id = PluginId::new(607);
        test.bridge.cancel_token(id);
        test.bridge.plugin_executor.register_plugin(id);
        let path = test._dirs[0]
            .path()
            .canonicalize()
            .unwrap()
            .join("describe.scm");
        std::fs::write(&path, source).unwrap();
        let config = PluginConfig::from_run_plugin(&RunPlugin {
            location: RunPluginLocation::File(path.clone()),
            ..Default::default()
        })
        .unwrap();
        let mut context = LoadingContext::new(
            &test.bridge,
            None,
            config,
            id,
            ClientId::new(1),
            None,
            Size { rows: 5, cols: 20 },
        )
        .unwrap();
        context
            .plugin_config
            .initial_userspace_configuration
            .insert("mode", "test");
        context.steel_fixture = Some(std::env::var_os("YINZ_STEEL_HISTORY").unwrap().into());
        context.plugin_own_cache_dir = path.with_file_name("cache");
        if let Some(declared) = scan {
            let readable = yinz_steel::manifest::readable_pane_declaration(source)
                .unwrap()
                .unwrap();
            assert_eq!(
                readable.applies(
                    context
                        .plugin_config
                        .initial_userspace_configuration
                        .inner()
                ),
                declared
            );
            test.bridge.panes.lock().unwrap().request(id, 0, shown());
            context.pane_ticket = Some(PaneTicket {
                load_id: 0,
                reload: false,
            });
            assert!(context.declare_pane(&test.bridge.senders).unwrap());
            assert_eq!(context.prefetched_source.as_ref().unwrap().path, path);
        }
        assert_eq!(context.prefetched_declaration, scan);
        assert_eq!(context.panes.lock().unwrap().scanned(id), scan);
        context
    }

    pub(super) fn capture() -> &'static Mutex<Vec<String>> {
        static START: std::sync::Once = std::sync::Once::new();
        START.call_once(|| {
            log::set_logger(&LOG).unwrap();
            log::set_max_level(log::LevelFilter::Info);
        });
        &LOG.0
    }

    pub(super) fn run(
        exit: Exit,
        declaration: &str,
        pane: &str,
        names: &str,
    ) -> Option<anyhow::Error> {
        capture();
        let primary = ClientId::new(1);
        let peer = ClientId::new(2);
        let gate = match exit {
            BeforePane | BeforeHeadless => Some(Initialized),
            AfterPane | Cancel => Some(Matched),
            DuringPane | DuringNames => Some(Command("describe-hold".into())),
            _ => None,
        };
        let mut test = TestBridge::new();
        let clients = [primary, peer];
        test.connect(&clients[..if gate.is_some() { 2 } else { 1 }]);
        let scan = (exit != NoScan).then_some(declaration == LITERAL);
        let context = prepare(&mut test, &source(declaration, pane, names, exit), scan);
        let id = context.plugin_id;
        let cancel = context.cancel.clone();
        let attachment = context.client_cancel.clone();
        let tokens = context.client_cancellations.lock().unwrap();
        assert!(Arc::ptr_eq(&tokens[&primary], &attachment));
        assert!(!attachment.load(Ordering::Acquire));
        assert!(!context.plugin_config.is_shared());
        assert!(test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .load_is_current(id, &cancel));
        if gate.is_some() {
            assert!(!tokens[&peer].load(Ordering::Acquire));
        }
        drop(tokens);
        let path = context.plugin_config.path.clone();
        let identity = crate::plugin_authoring::LogIdentity::new(
            &context.plugin_config.location,
            &path,
            &context.plugin_cwd,
        )
        .marker();
        let tag = format!("{identity} [steel:{}] ", path.display());
        let workers = crate::background_worker::tests::Observations::new(&path);
        let trace = Arc::new(Mutex::new(Trace {
            origin: Instant::now(),
            seconds: 0,
            timed: exit == Success,
            names: false,
            records: vec![],
        }));
        let observed = trace.clone();
        let _source = source_observation::observe(&path, move |g, phase| {
            if let source_observation::Phase::Evaluated(runtime) = phase {
                let wire = observed.clone();
                runtime.observe(move |event| wire.lock().unwrap().wire(g, event));
            }
        });
        let interrupted = Watched::new(false);
        let tripped = interrupted.clone();
        let (entered, started) = mpsc::sync_channel(1);
        let (release, wait) = mpsc::sync_channel(1);
        let barrier = Mutex::new(Some(wait));
        let observed = trace.clone();
        let generations = Arc::new(Mutex::new(Vec::new()));
        let seen = generations.clone();
        let pause = gate.clone();
        let _host = describe_observation::observe(&path, move |client, g, active, event| {
            if event == Initialized {
                seen.lock().unwrap().push((client, g));
            }
            if !seen.lock().unwrap().contains(&(client, g)) {
                return;
            }
            observed.lock().unwrap().host(g, active, event.clone());
            if event == Interrupted {
                *tripped.lock() = true;
            }
            if client == primary && Some(&event) == pause.as_ref() {
                let wait = barrier.lock().unwrap().take().unwrap();
                entered.send(active).unwrap();
                wait.recv_timeout(yinz_test_support::default_timeout())
                    .expect("release description stage");
            }
        });
        let (done, completion) = mpsc::channel();
        test.bridge.plugin_executor.execute_for_plugin_tagged(
            id,
            "describe load",
            false,
            move |senders, map, clients| {
                let mut loader = PluginLoader::new(context, senders, map, clients);
                let result = loader.start_plugin();
                drop(loader);
                done.send((result, crate::plugin_process::runtime_count()))
                    .unwrap();
            },
        );
        let held = HeldLoad {
            release,
            done: completion,
        };
        let (result, runtimes) = if gate.is_some() {
            let active = matches!(exit, DuringPane | DuringNames);
            assert_eq!(started.recv_timeout(rv::default_timeout()).unwrap(), active);
            if matches!(exit, AfterPane | DuringNames | Cancel) {
                let lines = trace.lock().unwrap().lines();
                assert_eq!(lines, [format!("{tag}pane"), format!("{tag}P")]);
            }
            if exit == Cancel {
                cancel.store(true, Ordering::Release);
            } else {
                test.bridge.remove_client(primary);
                assert!(attachment.load(Ordering::Acquire));
                assert!(!cancel.load(Ordering::Acquire));
            }
            if active {
                interrupted.wait_until(
                    "watcher interrupted active guest",
                    rv::default_timeout(),
                    |v| v.then_some(()),
                );
            }
            held.finish()
        } else {
            held.wait()
        };
        let survivor = match exit {
            BeforeHeadless | AfterPane | DuringNames => Some(peer),
            Success | NoScan => Some(primary),
            _ => None,
        };
        assert_eq!(result.is_ok(), survivor.is_some(), "{exit:?}: {result:?}");
        let ids = generations.lock().unwrap().clone();
        let old = ids[0].1;
        assert_eq!(ids[0].0, primary);
        assert_eq!(ids.len(), if survivor == Some(peer) { 2 } else { 1 });
        let live = ids.last().unwrap().1;
        if survivor == Some(peer) {
            assert_eq!(ids[1].0, peer);
            assert_ne!(live, old);
        }
        let expected = survivor.map(|c| (id, c)).into_iter().collect::<Vec<_>>();
        assert_eq!(runtimes, expected.len());
        assert_eq!(test.bridge.all_plugin_ids(), expected);
        test.settle(id);
        assert_eq!(test.bridge.all_plugin_ids(), expected);
        assert_eq!(executor_runtime_count(&test, id), expected.len());
        assert_eq!(
            test.bridge
                .plugin_map
                .lock()
                .unwrap()
                .has_available_instance(id),
            survivor.is_some()
        );
        let mut ticks = vec![];
        let mut subscriptions = vec![];
        for (instruction, _) in test.receiver::<PluginInstruction>().try_iter() {
            match instruction {
                PluginInstruction::PluginTick(i, c, g) => ticks.push((i, c, g)),
                PluginInstruction::PluginSubscribedToEvents(i, c, events, ..) => {
                    assert!(events.contains(&EventType::ConfigWasWrittenToDisk));
                    subscriptions.push((i, c));
                },
                _ => (),
            }
        }
        assert_eq!(subscriptions, expected);
        assert_eq!(
            ticks,
            survivor
                .map(|c| (id, c, live))
                .into_iter()
                .collect::<Vec<_>>()
        );
        if let Some(client) = survivor {
            let map = test.bridge.plugin_map.lock().unwrap();
            assert!(map.contains_generation(id, live));
            assert_eq!(
                map.get_running_plugin(id, Some(client))
                    .unwrap()
                    .lock()
                    .unwrap()
                    .generation(),
                Some(live)
            );
            drop(map);
            let (shutdown, _) = tokio::sync::mpsc::channel(1);
            test.bridge.plugin_tick(id, live, shutdown);
            test.settle(id);
            let rendered = frames_by_client(&mut test, id);
            if scan == Some(true) {
                assert_eq!(rendered, [(client, "size ready".into())]);
            } else {
                assert!(rendered.is_empty());
            }
            // Queue the barrier before unload unregisters this executor assignment.
            let release = test.hold_executor(id);
            test.bridge.unload_plugin(id).unwrap();
            let (tx, rx) = mpsc::channel();
            test.bridge
                .plugin_executor
                .execute_for_plugin(id, move |_, _, _| {
                    tx.send(crate::plugin_process::runtime_count()).unwrap();
                });
            release.send(()).unwrap();
            assert_eq!(rx.recv_timeout(rv::default_timeout()).unwrap(), 0);
        }
        assert!(test.bridge.all_plugin_ids().is_empty());
        workers.no_more();
        // A dropped mailbox routes a late completion as a plain generation event.
        for (client, g) in &ids {
            test.bridge
                .senders
                .send_plugin_event(id, *client, Some(*g), Event::InputReceived)
                .unwrap();
            assert!(test.receiver::<PluginInstruction>().try_iter().any(|(i,_)|
                matches!(i,PluginInstruction::PluginEvent(p,c,n,Event::InputReceived) if (p,c,n)==(id,*client,*g))));
        }
        assert!(LOG.0.lock().unwrap().is_empty());
        let observed = trace.lock().unwrap();
        observed.verify(exit, old, live, &tag);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if exit == Success {
            observed.verify_clock(old, &tag);
        }
        result.err().inspect(|error| {
            assert_eq!(
                error.to_string(),
                format!("failed to start the script plugin at '{}'", path.display())
            );
        })
    }

    impl Trace {
        fn lines(&self) -> Vec<String> {
            self.records
                .iter()
                .filter_map(|(_, _, step)| match step {
                    Step::Line(s) => Some(s.clone()),
                    _ => None,
                })
                .collect()
        }
        fn verify(&self, exit: Exit, old: u64, live: u64, tag: &str) {
            use Step::*;
            // Match every query and marker, including failed generic attempts.
            let mut actual = vec![];
            for (g, _, step) in &self.records {
                match step {
                    Host(
                        Describe(_) | Names | Invoke(_) | Command(_) | Comparing(..) | Matched
                        | RegistrationSkipped | Disposed,
                        _,
                    )
                    | Line(_)
                    | Transport(Wire::Stage(
                        _,
                        "Describe" | "DescribeNames" | "pane Invoke" | "names Invoke" | "Load"
                        | "Unload" | "entry Invoke",
                    )) => actual.push((*g, step.clone())),
                    _ => (),
                }
            }
            let mut expected = vec![];
            for (g, case) in [(old, exit), (live, Success)] {
                let mut push = |step| expected.push((g, step));
                let marker = |name: &str| Host(Command(format!("describe-{name}")), true);
                let line = |text: &str| Line(format!("{tag}{text}"));
                if !matches!(case, NoScan | BeforePane | BeforeHeadless) {
                    push(Host(Describe(json!({"mode":"test"})), true));
                    push(Transport(Wire::Stage("Call", "Describe")));
                    push(marker("pane"));
                    if exit == DuringPane {
                        push(marker("hold"));
                    }
                    if case != DuringPane {
                        push(line("pane"));
                        push(line("P"));
                    }
                }
                if !matches!(case, NoScan | PaneError | DuringPane) {
                    let scanned = exit != BeforeHeadless && case != Mismatch;
                    let evaluated =
                        !matches!(case, BeforePane | BeforeHeadless) && exit != BeforeHeadless;
                    push(Host(Comparing(scanned, evaluated), false));
                    if scanned == evaluated {
                        push(Host(Matched, false));
                    }
                }
                if matches!(case, Success | NoScan | DuringNames | NamesError | Roster) {
                    push(Host(Names, true));
                    push(Transport(Wire::Stage("Call", "DescribeNames")));
                    push(marker("names"));
                    if exit == DuringNames {
                        push(marker("hold"));
                    }
                    if case != DuringNames {
                        push(line("names"));
                        push(line("N"));
                    }
                }
                if matches!(case, AfterPane | BeforeHeadless) {
                    push(Host(RegistrationSkipped, false));
                }
                if matches!(case, Success | NoScan) {
                    push(Transport(Wire::Stage("Call", "Load")));
                    push(Transport(Wire::Stage("Call", "Unload")));
                }
                push(Host(Disposed, false));
                if live == old || case == Success {
                    break;
                }
            }
            assert_eq!(actual, expected, "{exit:?}");
            if matches!(exit, DuringNames | DuringPane) {
                let start = self
                    .records
                    .iter()
                    .position(|(_, _, s)| matches!(s, Host(Interrupted, true)))
                    .unwrap();
                let before_dispose = self.records[start..]
                    .iter()
                    .take_while(|(_, _, s)| *s != Host(Disposed, false))
                    .collect::<Vec<_>>();
                assert!(before_dispose
                    .iter()
                    .any(|(_, _, s)| *s == Host(Finish(false), true)));
                assert!(!before_dispose
                    .iter()
                    .any(|(_, _, s)| *s == Transport(Wire::Validated)));
            }
        }
    }
}

use description::{run as describe_load, Exit as DescriptionExit, EMPTY, HIDDEN, LITERAL, NORMAL};

fn description_error(error: anyhow::Error, reason: &str) {
    let causes = error
        .chain()
        .skip(1)
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    assert_eq!(causes, [reason]);
}

#[test]
fn describe_scan_mismatch_prevents_discovery() {
    description_error(
        describe_load(DescriptionExit::Mismatch, HIDDEN, NORMAL, EMPTY).unwrap(),
        "(yinz-declare-pane) must appear literally at the top level of the entry file (found no pane, evaluated a pane)");
}

#[test]
fn describe_matched_scan_seals_before_discovery() {
    assert!(describe_load(DescriptionExit::Success, LITERAL, NORMAL, EMPTY).is_none());
}

#[test]
fn describe_without_scan_only_discovers() {
    assert!(describe_load(DescriptionExit::NoScan, "", NORMAL, EMPTY).is_none());
}

#[test]
fn describe_detach_before_pane_scanned_pane() {
    description_error(
        describe_load(DescriptionExit::BeforePane, LITERAL, NORMAL, EMPTY).unwrap(),
        "(yinz-declare-pane) must appear literally at the top level of the entry file (found a pane, evaluated no pane)");
}

#[test]
fn describe_detach_before_pane_scanned_headless() {
    assert!(describe_load(DescriptionExit::BeforeHeadless, "", NORMAL, EMPTY).is_none());
}

#[test]
fn describe_detach_after_matched_pane() {
    assert!(describe_load(DescriptionExit::AfterPane, LITERAL, NORMAL, EMPTY).is_none());
}

#[test]
fn describe_detach_during_names() {
    assert!(describe_load(DescriptionExit::DuringNames, LITERAL, NORMAL, EMPTY).is_none());
}

#[test]
fn describe_detach_during_pane_is_fatal() {
    let error = describe_load(DescriptionExit::DuringPane, LITERAL, NORMAL, EMPTY).unwrap();
    // The gate only releases after the watcher has retired and reaped the child.
    use std::os::unix::process::ExitStatusExt;
    let status = std::process::ExitStatus::from_raw(libc::SIGKILL);
    description_error(error, &format!("Steel worker exited with {status}: "));
}

#[test]
fn describe_whole_load_cancel_stops_discovery() {
    description_error(
        describe_load(DescriptionExit::Cancel, LITERAL, NORMAL, EMPTY).unwrap(),
        crate::plugin_map::CANCELLED_BY_HOST,
    );
}

fn description_shape(error: anyhow::Error, context: &str, cause: serde_json::Error) {
    assert_eq!(error.chain().count(), 3);
    assert_eq!(error.chain().nth(1).unwrap().to_string(), context);
    assert!(
        error
            .downcast_ref::<serde_json::Error>()
            .unwrap()
            .to_string()
            == cause.to_string()
    );
}

#[test]
fn describe_loader_keeps_stage_causes() {
    use serde_json::json;
    use DescriptionExit::*;
    description_shape(
        describe_load(PaneError, LITERAL, "42", EMPTY).unwrap(),
        "reading the Steel pane declaration",
        serde_json::from_value::<bool>(json!(42)).unwrap_err(),
    );
    description_shape(
        describe_load(NamesError, LITERAL, NORMAL, r#"(list "" #f)"#).unwrap(),
        "reading Steel worker names",
        serde_json::from_value::<Vec<String>>(json!(["", false])).unwrap_err(),
    );
    for (exit, pane, names) in [
        (PaneError, "(lambda () #t)", EMPTY),
        (NamesError, NORMAL, "(lambda () #t)"),
    ] {
        description_error(
            describe_load(exit, LITERAL, pane, names).unwrap(),
            "Scheme value cannot cross the JSON bridge",
        );
    }
    for (exit, pane, names, hook) in [
        (
            PaneError,
            r#"(error "broken")"#,
            EMPTY,
            "yinz-pane-declared?",
        ),
        (
            NamesError,
            NORMAL,
            r#"(error "broken")"#,
            "yinz-worker-names",
        ),
    ] {
        let error = describe_load(exit, LITERAL, pane, names).unwrap();
        let inner = error.root_cause().to_string();
        assert!(
            inner.starts_with(&format!("calling Steel function {hook}:"))
                && inner.contains("broken"),
            "{inner}"
        );
    }
}
fn long_description(list: bool, over: bool) -> String {
    let n = if list { 2 } else { 4 } + usize::from(over);
    assert_eq!(
        (if list { 34 } else { 32 }) + 6 * 16_777_210 + n,
        100_663_296 + usize::from(over)
    );
    let text = format!(
        r#"(string-append (make-string 16777210 (integer->char 27)) "{}")"#,
        "x".repeat(n)
    );
    if list {
        format!("(list {text})")
    } else {
        text
    }
}

#[test]
fn describe_admitted_scalar_keeps_loader_cause() {
    let error = describe_load(
        DescriptionExit::NamesError,
        LITERAL,
        NORMAL,
        &long_description(false, false),
    )
    .unwrap();
    let raw = serde_json::Value::String("\x1b".repeat(16_777_210) + "xxxx");
    let cause = serde_json::from_value::<Vec<String>>(raw).unwrap_err();
    assert!(cause.to_string().ends_with("expected a sequence"));
    description_shape(error, "reading Steel worker names", cause);
}

#[test]
fn describe_admitted_list_reaches_name_limit() {
    description_error(
        describe_load(
            DescriptionExit::Roster,
            LITERAL,
            NORMAL,
            &long_description(true, false),
        )
        .unwrap(),
        "a Steel plugin supports up to 16 workers with names of 1–128 bytes",
    );
}

#[test]
fn describe_pane_over_limit_keeps_captures() {
    description_error(
        describe_load(
            DescriptionExit::PaneError,
            LITERAL,
            &long_description(false, true),
            EMPTY,
        )
        .unwrap(),
        description::LIMIT,
    );
}

#[test]
fn describe_names_over_limit_keeps_captures() {
    description_error(
        describe_load(
            DescriptionExit::NamesError,
            LITERAL,
            NORMAL,
            &long_description(false, true),
        )
        .unwrap(),
        description::LIMIT,
    );
}

fn shipping_scan(exit: DescriptionExit, declaration: &str, scan: Option<bool>) {
    use crate::plugin_process::source_observation::{observe, Phase};
    for owned in [false, true] {
        let mut test = TestBridge::new();
        test.connect(&[ClientId::new(1)]);
        let source = description::source(declaration, NORMAL, EMPTY, exit);
        let mut ctx = description::prepare(&mut test, &source, scan);
        ctx.steel_fixture = None;
        ctx.owned_steel = owned;
        let id = ctx.plugin_id;
        let observed = Arc::new(Mutex::new(vec![]));
        let sink = observed.clone();
        let _watch = observe(&ctx.plugin_config.path, move |g, phase| {
            if let Phase::Evaluated(runtime) = phase {
                let sink = sink.clone();
                runtime.observe(move |event| {
                    use yinz_steel::worker::Observation::*;
                    match event {
                        Stage("Call", op) => sink.lock().unwrap().push((g, op)),
                        Budget(start, end) => assert_eq!(end - start, Duration::from_secs(30)),
                        _ => {},
                    }
                    std::time::Instant::now()
                });
            }
        });
        let result = test.load(ctx);
        let expected = match exit {
            DescriptionExit::Mismatch => {
                description_error(result.unwrap_err(),"(yinz-declare-pane) must appear literally at the top level of the entry file (found no pane, evaluated a pane)");
                assert_eq!(executor_runtime_count(&test, id), 0);
                vec!["Describe"]
            },
            DescriptionExit::NoScan => {
                result.unwrap();
                vec!["DescribeNames", "Load"]
            },
            DescriptionExit::Success => {
                result.unwrap();
                vec!["Describe", "DescribeNames", "Load"]
            },
            _ => unreachable!(),
        };
        let calls = observed.lock().unwrap().clone();
        assert_eq!(
            calls.iter().map(|(_, op)| *op).collect::<Vec<_>>(),
            expected
        );
        assert!(calls.iter().all(|(g, _)| *g == calls[0].0));
        test.bridge.unload_plugin(id).unwrap();
    }
}

#[test]
fn v1_confined_describe_matched_scan() {
    shipping_scan(DescriptionExit::Success, LITERAL, Some(true))
}
#[test]
fn v1_confined_describe_absent_scan() {
    shipping_scan(DescriptionExit::NoScan, "", None)
}
#[test]
fn v1_confined_describe_scan_mismatch() {
    shipping_scan(DescriptionExit::Mismatch, HIDDEN, Some(false))
}

#[test]
fn v1_parent_worker_launch_provenance() {
    use crate::plugin_process::source_observation::{observe, Phase};
    for owned in [true, false] {
        let mut test = TestBridge::new();
        let mut ctx = test.context(
            51,
            1,
            r#"(yinz-register-workers (hash "task" (lambda (a b) #f)))"#,
        );
        ctx.owned_steel = owned;
        let (tx, rx) = mpsc::channel();
        let _watch = observe(&ctx.plugin_config.path, move |g, phase| {
            if let Phase::Evaluated(runtime) = phase {
                let r = runtime.ready().unwrap();
                tx.send((
                    g,
                    r.runner.name.clone(),
                    r.capabilities
                        .iter()
                        .any(|s| s == yinz_plugin_protocol::v1::NATIVE),
                ))
                .unwrap();
            }
        });
        let id = ctx.plugin_id;
        test.load(ctx).unwrap();
        let mut generations = vec![];
        for _ in 0..2 {
            let (g, runner, native) = rx.recv_timeout(rv::default_timeout()).unwrap();
            assert_eq!(runner, "steel");
            assert_eq!(native, owned);
            generations.push(g);
        }
        assert_ne!(generations[0], generations[1]);
        test.bridge.unload_plugin(id).unwrap();
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn v1_worker_guard_release_and_phase_budgets() {
    use crate::background_worker::tests::{Observations, Step};
    use crate::plugin_process::source_observation::{observe, Phase};
    let dir = tempdir().unwrap();
    let mut test = TestBridge::new();
    let plugins = dir.path().canonicalize().unwrap().join("plugins");
    let tree = plugins.join("builtins");
    write_generation(&tree, "probe.scm", "stationary");
    let path = tree.join("probe.scm");
    let source = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        format!("{source} (display parent-label) (display worker-label)"),
    )
    .unwrap();
    let url = url::Url::from_file_path(&path).unwrap();
    let expected = format!(
        "parent/entry-stationary/dep-stationary/{url}worker/entry-stationary/dep-stationary/{url}"
    );
    let id = PluginId::new(52);
    test.bridge.cancel_token(id);
    test.bridge.plugin_executor.register_plugin(id);
    let data = dir.path().canonicalize().unwrap();
    let run = yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(
        "file:probe.scm",
        Some(data.clone()),
    )
    .unwrap();
    let cfg = PluginConfig::from_run_plugin(&run).unwrap();
    let mut ctx = LoadingContext::new(
        &test.bridge,
        None,
        cfg,
        id,
        ClientId::new(1),
        None,
        Size { rows: 5, cols: 20 },
    )
    .unwrap();
    ctx.plugin_own_cache_dir = data.join("cache");
    ctx.yinz_data_dir = data;
    ctx.user_plugin_dir = Some(tree);
    test.bridge.panes.lock().unwrap().request(id, 0, shown());
    ctx.pane_ticket = Some(PaneTicket {
        load_id: 0,
        reload: false,
    });
    ctx.owned_steel = true;
    ctx.prefetched_declaration = None;
    ctx.prefetched_source = None;
    ctx.declare_pane(&test.bridge.senders).unwrap();
    assert!(source_lock_blocked(&plugins));
    let id = ctx.plugin_id;
    let obs = Observations::new(&path);
    let (tx, rx) = mpsc::channel();
    let lock = plugins.clone();
    let (release, gate) = mpsc::sync_channel(1);
    let gate = Mutex::new(gate);
    let first = std::sync::OnceLock::new();
    let traces = Arc::new(Mutex::new(HashMap::new()));
    let recorded = traces.clone();
    let _watch = observe(&path, move |g, p| {
        let parent = *first.get_or_init(|| g) == g;
        let locked = source_lock_blocked(&lock);
        match p {
            Phase::Ready(runtime) => {
                if !parent {
                    gate.lock()
                        .unwrap()
                        .recv_timeout(rv::default_timeout())
                        .unwrap();
                }
                let trace = Arc::new(Mutex::new(Vec::new()));
                recorded.lock().unwrap().insert(g, trace.clone());
                runtime.trace_wire(move |write, bytes| {
                    if !write {
                        trace.lock().unwrap().extend_from_slice(bytes);
                    }
                });
                if !parent {
                    let tx = tx.clone();
                    let lock = lock.clone();
                    runtime.observe(move |event| {
                        if let yinz_steel::worker::Observation::Budget(start, end) = event {
                            assert_eq!(end - start, Duration::from_secs(30));
                            let _ = tx.send((g, "budget", source_lock_blocked(&lock)));
                        }
                        std::time::Instant::now()
                    });
                }
            },
            Phase::Evaluated(_) => {
                let trace = recorded.lock().unwrap()[&g].clone();
                let bytes = std::mem::take(&mut *trace.lock().unwrap());
                let mut frame = bytes.as_slice();
                let kind = if parent {
                    "Finished"
                } else {
                    assert_eq!(&frame[..4], b"YZC1");
                    assert_eq!(&frame[4..12], &2u64.to_be_bytes());
                    frame = &frame[20..];
                    "Evaluated"
                };
                let msg: serde_json::Value = yinz_plugin_protocol::v1::CODEC
                    .read_json(&mut frame)
                    .unwrap();
                assert!(frame.is_empty());
                assert_eq!(msg[kind]["output"], expected);
                tx.send((g, "evaluated", locked)).unwrap();
            },
            Phase::Released => tx.send((g, "released", locked)).unwrap(),
        }
    });
    test.load(ctx).unwrap();
    obs.spawned();
    release.send(()).unwrap();
    let next = || rx.recv_timeout(rv::default_timeout()).unwrap();
    let (parent, phase, locked) = next();
    assert_eq!((phase, locked), ("evaluated", true));
    let (worker, phase, locked) = next();
    assert_ne!(parent, worker);
    assert_eq!((phase, locked), ("budget", true));
    assert_eq!(next(), (worker, "evaluated", true));
    assert_eq!(next(), (worker, "released", false));
    assert!(!source_lock_blocked(&plugins));
    let bind = obs.next(Step::Bind).unwrap();
    assert!(traces.lock().unwrap()[&worker].lock().unwrap().is_empty());
    assert!(rx.try_recv().is_err());
    obs.no_more();
    bind.send(()).unwrap();
    obs.next(Step::Bound(false));
    let metadata = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .reload_metadata(id)
        .unwrap();
    assert_eq!(metadata.resolved_source_path.as_ref(), Some(&path));
    assert_eq!(metadata.config.location, run.location);
    let (g, phase, locked) = next();
    assert_eq!((g, phase, locked), (worker, "budget", false));
    test.bridge.unload_plugin(id).unwrap();
}

#[test]
fn v1_configured_git_location_and_split_lifetime() {
    use yinz_types::input::git_plugin::{GitPlugin, GitRevision};
    let mut test = TestBridge::new();
    let mut ctx = test.context(53, 1, "(void)");
    let log = strict_peer(&test, &mut ctx, "");
    let mut env = crate::test_env::test_env();
    env.strict_peer = ctx.strict_peer;
    let path = ctx.plugin_config.path.canonicalize().unwrap();
    let git = GitPlugin {
        repo: "https://example.invalid/owner/repo".into(),
        entrypoint: "53.scm".into(),
        revision: Some(GitRevision::Branch("topic".into())),
    };
    env.plugin_config.location = RunPluginLocation::Git(git);
    env.plugin_config.repository_root = Some(path.parent().unwrap().to_owned());
    env.plugin_config.installed_commit = Some("a".repeat(40));
    env.plugin_config.path = path.clone();
    let mut instance =
        crate::plugin_process::PluginProcess::new("(void)", &path, env, Arc::default()).unwrap();
    let lines = std::fs::read_to_string(log).unwrap();
    let msg: serde_json::Value = serde_json::from_str(lines.lines().nth(1).unwrap()).unwrap();
    let init = &msg["Initialize"];
    assert_eq!(init["plugin"]["generation"], instance.generation());
    assert_eq!(
        init["plugin"]["location"]["Git"]["revision"]["Branch"],
        "topic"
    );
    assert_eq!(
        init["runner"]["root"]["location"]["Git"]["revision"]["Commit"],
        "a".repeat(40)
    );
    assert_eq!(init["entry"], path.to_str().unwrap());
    assert_eq!(init["root"], path.parent().unwrap().to_str().unwrap());
    instance.dispose_with_cleanup(false);
    assert!(instance.is_disposed());
    let mut previous = instance.generation();
    for revision in [
        GitRevision::Branch("topic".repeat(1600)),
        GitRevision::Tag("tag".repeat(2700)),
    ] {
        use crate::plugin_process::source_observation::{observe, Phase};
        let mut env = crate::test_env::test_env();
        env.reduced_steel = true;
        env.plugin_config = instance.env().plugin_config.clone();
        let RunPluginLocation::Git(git) = &mut env.plugin_config.location else {
            panic!()
        };
        git.revision = Some(revision);
        let configured = env.plugin_config.location.clone();
        let trace = Arc::new(Mutex::new(Vec::new()));
        let writes = trace.clone();
        let _watch = observe(&path, move |_, phase| {
            if let Phase::Ready(runtime) = phase {
                let writes = writes.clone();
                runtime.trace_wire(move |send, bytes| {
                    if send {
                        writes.lock().unwrap().extend_from_slice(bytes);
                    }
                });
            }
        });
        let mut split =
            crate::plugin_process::PluginProcess::new("(void)", &path, env, Arc::default())
                .unwrap();
        assert_ne!(split.generation(), previous);
        previous = split.generation();
        assert_eq!(split.env().plugin_config.location, configured);
        let bytes = trace.lock().unwrap();
        let mut rest = bytes.as_slice();
        for tag in ["SInit", "SMeta", "SRoot"] {
            assert_eq!(&rest[..4], b"YZC1");
            assert_eq!(&rest[4..12], &2u64.to_be_bytes());
            rest = &rest[20..];
            let part: serde_json::Value = yinz_plugin_protocol::v1::CODEC
                .read_json(&mut rest)
                .unwrap();
            assert!(part.get(tag).is_some());
            if tag == "SInit" {
                assert_eq!(part[tag]["generation"], previous);
                assert_eq!(part[tag]["location_ref"], previous);
                assert_eq!(part[tag]["role"], "parent");
            } else if tag == "SRoot" {
                assert_eq!(
                    part[tag]["root"]["location"]["Git"]["revision"]["Commit"],
                    "a".repeat(40)
                );
                assert_eq!(part[tag]["root"]["entry"], path.to_str().unwrap());
            }
        }
        assert!(rest.is_empty());
        drop(bytes);
        split.dispose_with_cleanup(false);
        assert!(split.is_disposed());
    }
}

#[test]
fn v1_strict_named_publication_and_cleanup() {
    use crate::background_worker::tests::{Live, Step};
    for fail in [false, true] {
        let mut w = Live::new(&format!(
            r#"(display "eval") (yinz-log "first")
            (yinz-register-workers (hash "task" (lambda (a b) #f)))
            (define orig yinz-worker-bind)
            (set! yinz-worker-bind (lambda (n) (orig n) (display "bind") (yinz-log "second") {}))"#,
            if fail {
                r#"(error "stopped")"#
            } else {
                "json-null"
            }
        ));
        let gate = w.hold(Step::Bind);
        let ports = |w: &Live| {
            w.records()
                .into_iter()
                .filter_map(|(_, line)| line.rsplit_once("] ").map(|(_, body)| body.to_owned()))
                .filter(|line| matches!(line.as_str(), "eval" | "first" | "bind" | "second"))
                .collect::<Vec<_>>()
        };
        assert_eq!(ports(&w), ["eval", "first"], "{:?}", w.records());
        gate.send(()).unwrap();
        if fail {
            w.failed("stopped")
        } else {
            w.bound(false)
        }
        assert_eq!(
            ports(&w),
            ["eval", "first", "bind", "second"],
            "{:?}",
            w.records()
        );
        w.finish(!fail);
    }
}

#[test]
fn v1_worker_disposal_at_startup_boundaries() {
    use crate::plugin_process::source_observation::{observe, Phase};
    for (native, target) in [
        (false, "ready"),
        (true, "ready"),
        (true, "eval"),
        (true, "checkpoint"),
        (true, "bind"),
    ] {
        let mut test = TestBridge::new();
        let mut ctx=test.context(54,1,r#"(yinz-register-workers (hash "task" (lambda (a b) #f))) (define (load cfg) (error "load stopped"))"#);
        ctx.owned_steel = native;
        let (arrival, entered) = mpsc::sync_channel(1);
        let (release, gate) = mpsc::sync_channel(1);
        let gate = Arc::new(Mutex::new(gate));
        let first = std::sync::OnceLock::new();
        let watch = observe(&ctx.plugin_config.path, move |g, phase| {
            if g == *first.get_or_init(|| g) {
                return;
            }
            let arrival = arrival.clone();
            let gate = gate.clone();
            let hold = move || {
                arrival.send(g).unwrap();
                gate.lock()
                    .unwrap()
                    .recv_timeout(rv::default_timeout())
                    .unwrap();
            };
            match phase {
                Phase::Ready(_) if target == "ready" => hold(),
                Phase::Evaluated(_) if target == "checkpoint" => hold(),
                Phase::Ready(runtime) if matches!(target, "eval" | "bind") => {
                    let budgets = std::sync::atomic::AtomicUsize::new(0);
                    runtime.observe(move |event| {
                        if matches!(event, yinz_steel::worker::Observation::Budget(..))
                            && budgets.fetch_add(1, Ordering::Relaxed)
                                == usize::from(target == "bind")
                        {
                            hold();
                        }
                        std::time::Instant::now()
                    });
                },
                _ => {},
            }
        });
        let held = HeldLoad::start(&test, ctx);
        let old = entered.recv_timeout(rv::default_timeout()).unwrap();
        held.release.send(()).unwrap();
        let r = test.owner().wait(|r| {
            r.events
                .iter()
                .any(|e| matches!(e, rv::Event::Send(_, "worker exit", true)))
        });
        let id = r.id("worker:task");
        assert!(r.joined(id).is_none());
        assert!(held.done.try_recv().is_err());
        release.send(()).unwrap();
        let (result, count) = held.wait();
        assert!(format!("{:#}", result.unwrap_err()).contains("load stopped"));
        assert_eq!(count, 0);
        assert!(test.bridge.all_plugin_ids().is_empty());
        let report = test.owner().wait(|r| r.joined(id).is_some());
        assert_eq!(report.joined(id), Some(true));
        drop(watch);
        let replacement = test.context(54, 1, "(void)");
        let (tx, rx) = mpsc::channel();
        let _watch = observe(&replacement.plugin_config.path, move |g, phase| {
            if matches!(phase, Phase::Evaluated(_)) {
                tx.send(g).unwrap();
            }
        });
        test.load(replacement).unwrap();
        assert_ne!(rx.recv_timeout(rv::default_timeout()).unwrap(), old);
    }

    // Fail before creating the second or third thread. The loader itself must
    // cancel and collect all previous starts before reporting the error.
    for (fail, started) in [
        ("second", &["first"][..]),
        ("third", &["first", "second"][..]),
    ] {
        let mut test = TestBridge::new();
        let ctx = test.context(
            55,
            1,
            r#"
            (define (handler a b) #f)
            (yinz-register-workers (hash "first" handler "second" handler "third" handler))
            (set! yinz-worker-names (lambda () '("first" "second" "third")))"#,
        );
        let obs = crate::background_worker::tests::Observations::new(&ctx.plugin_config.path);
        obs.fail_spawn(fail);
        let error = test.load(ctx).unwrap_err();
        assert!(format!("{error:#}").contains(&format!("injected spawn failure for {fail}")));
        assert!(test.bridge.all_plugin_ids().is_empty());
        let report = test.owner().wait(|r| {
            r.events
                .iter()
                .filter(|e| matches!(e, rv::Event::Joined(..)))
                .count()
                >= started.len()
        });
        for name in started {
            assert_eq!(
                report.joined(report.id(&format!("worker:{name}"))),
                Some(true)
            );
        }
        assert!(!report
            .events
            .iter()
            .any(|e| matches!(e,rv::Event::Spawn(_,name,_) if name == &format!("worker:{fail}"))));
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn verified_pin_reaches_both_role_specs() {
    use yinz_plugin_protocol::v1::{Role, Worker};
    const NAME: &str =
        "plugin_bridge::plugin_bridge_tests::loader_tests::verified_pin_reaches_both_role_specs";
    let verified = std::env::var_os("YINZ_PIN_PROBE").is_some();
    {
        let mut test = TestBridge::new();
        let crate::PinnedGeneration(_builtins, pin) =
            crate::pin_generation(test._dirs[0].path()).unwrap();
        assert_eq!(pin.verified_image().unwrap(), verified);
        let image = pin.image();
        assert_eq!(image.is_some(), verified);
        crate::assign_worker(&mut test.bridge, pin.clone());
        let check = move |p: &Option<Arc<crate::plugin_authoring::worker::PinnedExecutable>>| {
            let actual = p.as_ref().unwrap();
            assert!(Arc::ptr_eq(&pin, actual));
            if let Some(image) = &image {
                assert!(Arc::ptr_eq(image, &actual.image().unwrap()));
            } else {
                assert!(actual.image().is_none());
            }
            pin.clone()
        };
        check(&test.bridge.worker_image);
        let context = test.context(1, 1, SOURCE);
        check(&context.worker_image);
        let id = context.plugin_id;
        let (tx, rx) = mpsc::sync_channel(2);
        assert!(test.bridge.plugin_executor.execute_for_plugin_tagged(
            id,
            "inspect pins",
            false,
            move |senders, map, clients| {
                let loader = PluginLoader::new(context, senders, map, clients);
                check(&loader.worker_image);
                for (env, worker) in loader.role_envs().into_iter().zip([None, Some("task")]) {
                    let pin = check(&env.worker_image);
                    let spec = loader
                        .registry
                        .steel(SOURCE.into(), &env.plugin_config.path)
                        .unwrap();
                    tx.send(spec.inspect_steel(&env, worker, &pin)).unwrap();
                }
            }
        ));
        assert_eq!(
            rx.recv_timeout(rv::default_timeout()).unwrap(),
            Role::Parent
        );
        assert_eq!(
            rx.recv_timeout(rv::default_timeout()).unwrap(),
            Role::Worker(Worker {
                name: "task".into()
            })
        );
        test.wait_for_executor(id);
        test.bridge.plugin_executor.unregister_plugin(id);
    }
    if verified {
        println!("verified-pin {NAME}");
    } else {
        crate::steel::launch_tests::exact_child(NAME);
    }
}

#[test]
fn runner_preparation_precedes_enqueue_and_mismatch_stops_load() {
    preparation::run(preparation::Case::Mismatch);
}

#[test]
fn runner_preparation_peer_ticket_and_attachment() {
    preparation::run(preparation::Case::Peers);
}

#[test]
fn runner_preparation_worker_dispatch() {
    preparation::run(preparation::Case::Workers);
}

mod preparation {
    use super::*;
    use crate::plugin_process::{
        describe_observation::{self as host, Event as Report},
        preparation_observation::{self as trace, Event as Step, Input, ProcessId, Trace},
        source_observation::{self, Phase},
        PluginProcess, Recipe, RunnerSpec,
    };
    use crate::runner::{Entry, PreparedEntry, Runner};
    use crate::runner_registry::RunnerRegistry;
    use crate::steel::preparation::Steel;
    use std::{
        path::Path,
        sync::atomic::AtomicUsize,
        thread::{self, ThreadId},
    };
    use yinz_plugin_protocol::v1::{Role, Worker};
    use yinz_types::pane_declaration::PaneDeclaration;
    use Step::*;

    #[derive(Debug, Clone, Copy, PartialEq)]
    pub(super) enum Case {
        Mismatch,
        Peers,
        Workers,
    }

    const PANE: &str = r#"
        (yinz-declare-pane)
        (define (load config) #f)
        (define (render rows cols) "ready")
    "#;
    const WORKERS: &str = r#"
        (yinz-register-workers (hash "decoy" (lambda (a b) #f)
                                     "zeta" (lambda (a b) #f)
                                     "alpha" (lambda (a b) #f)))
        (set! yinz-worker-names (lambda () '("decoy" "zeta" "alpha" "zeta")))
    "#;

    #[derive(Debug, Default)]
    pub(super) struct Recording {
        pub trace: Trace,
        registry: Arc<RunnerRegistry>,
        mismatch: bool,
        reads: AtomicUsize,
        specs: AtomicUsize,
    }

    fn process_id(process: &PluginProcess) -> ProcessId {
        ProcessId::new(process.env(), process.generation())
    }

    impl Runner for Recording {
        fn read_entry(
            &self,
            config: &PluginConfig,
            directories: [Option<&Path>; 2],
            data: &Path,
        ) -> Result<Entry> {
            let serial = self.reads.fetch_add(1, Ordering::Relaxed) + 1;
            self.trace.lock().push(Read(serial, thread::current().id()));
            let entry = Steel.read_entry(config, directories, data)?;
            self.trace
                .lock()
                .push(Selected(serial, Input::selected(&entry)));
            Ok(entry)
        }

        fn prepare(&self, entry: Entry, scan: bool) -> Result<PreparedEntry> {
            self.trace.lock().push(Prepare(
                Input::selected(&entry),
                scan,
                thread::current().id(),
            ));
            let mut prepared = Steel.prepare(entry, scan)?;
            if self.mismatch {
                prepared.declaration = Some(PaneDeclaration::Always);
            }
            self.trace.lock().push(Prepared(
                Input::prepared(&prepared),
                prepared.declaration.clone(),
                prepared.confirm_if_scanned,
            ));
            Ok(prepared)
        }

        fn spec(&self, prepared: &PreparedEntry, registry: &RunnerRegistry) -> Result<RunnerSpec> {
            assert!(std::ptr::eq(registry, self.registry.as_ref()));
            let serial = self.specs.fetch_add(1, Ordering::Relaxed) + 1;
            self.trace
                .lock()
                .push(Factory(serial, Input::prepared(prepared)));
            assert!(source_lock_blocked(
                prepared.path.parent().unwrap().parent().unwrap()
            ));
            let mut spec = Steel.spec(prepared, registry)?;
            let Recipe::Steel(recipe) = &mut spec.recipe else {
                panic!("expected Steel recipe")
            };
            recipe.serial = Some(serial);
            Ok(spec)
        }

        fn pane_declared(
            &self,
            process: &mut PluginProcess,
            config: &BTreeMap<String, String>,
        ) -> Result<bool> {
            self.trace
                .lock()
                .push(Confirm(process_id(process), config.clone()));
            let evaluated = Steel.pane_declared(process, config)?;
            self.trace
                .lock()
                .push(Confirmed(process_id(process), evaluated));
            Ok(evaluated)
        }

        fn mismatch(&self, scanned: bool, evaluated: bool) -> String {
            Steel.mismatch(scanned, evaluated)
        }

        fn worker_names(
            &self,
            prepared: &PreparedEntry,
            process: &mut PluginProcess,
        ) -> Result<Vec<String>> {
            self.trace
                .lock()
                .push(Discover(process_id(process), Input::prepared(prepared)));
            let raw = Steel.worker_names(prepared, process)?;
            // A direct Steel call would also launch the decoy. Keep the
            // duplicate so the real loader has to deduplicate the result.
            let mut names = raw.clone();
            names.retain(|name| name != "decoy");
            self.trace.lock().push(Names(
                process_id(process),
                Input::prepared(prepared),
                raw,
                names.clone(),
            ));
            Ok(names)
        }
    }

    fn additions(test: &TestBridge) -> Vec<PluginId> {
        test.receiver::<ScreenInstruction>()
            .try_iter()
            .filter_map(|(i, _)| match i {
                ScreenInstruction::AddPlugin(request) => Some(request.plugin_id),
                _ => None,
            })
            .collect()
    }

    fn before_send(test: &TestBridge, id: PluginId, trace: Trace) -> Arc<AtomicUsize> {
        let panes = test.bridge.panes.clone();
        let screen = test.receiver::<ScreenInstruction>();
        test.bridge.plugin_executor.before_load(id, move || {
            // Inside the executor lock. Never wait for the ledger or screen.
            let ledger = panes
                .try_lock()
                .ok()
                .map(|p| (p.scanned(id), p.surface(id), p.pending(id)));
            let adds = screen
                .try_iter()
                .filter_map(|(i, _)| match i {
                    ScreenInstruction::AddPlugin(request) => Some(request.plugin_id),
                    _ => None,
                })
                .collect();
            trace.lock().push(Enqueue(ledger, adds));
        })
    }

    fn executor_thread(test: &TestBridge, id: PluginId) -> ThreadId {
        let (tx, rx) = mpsc::sync_channel(1);
        test.bridge
            .plugin_executor
            .execute_for_plugin(id, move |_, _, _| {
                tx.send(thread::current().id()).unwrap();
            });
        rx.recv_timeout(rv::default_timeout()).unwrap()
    }

    fn mapped(test: &TestBridge, plugin: PluginId, client: ClientId, path: &Path) -> ProcessId {
        let map = test.bridge.plugin_map.lock().unwrap();
        assert!(map.contains(plugin, client));
        let running = map.get_running_plugin(plugin, Some(client)).unwrap();
        drop(map);
        let running = running.lock().unwrap();
        assert!(!running.is_unavailable());
        assert_eq!(running.env().resolved_source_path.as_deref(), Some(path));
        assert!(!running.env().plugin_config.is_shared());
        ProcessId {
            plugin,
            client,
            instance: running.instance_id,
            generation: running.generation().unwrap(),
            path: Some(path.to_owned()),
        }
    }

    fn completion(test: &mut TestBridge, id: PluginId, ticket: u64, parents: &[ProcessId]) {
        let mut replay = vec![];
        let mut ticks = vec![];
        for (i, _) in test.receiver::<PluginInstruction>().try_iter() {
            match i {
                PluginInstruction::PluginFailed { error, .. } => panic!("{error}"),
                PluginInstruction::ApplyCachedEvents {
                    plugin_ids,
                    load_id,
                    done_receiving_permissions,
                } => {
                    replay.push((plugin_ids, load_id, done_receiving_permissions));
                },
                PluginInstruction::PluginTick(i, c, g) => ticks.push((i, c, g)),
                _ => {},
            }
        }
        assert_eq!(replay, [(vec![id], ticket, false)]);
        assert_eq!(
            ticks,
            parents
                .iter()
                .map(|p| (id, p.client, p.generation))
                .collect::<Vec<_>>()
        );
        test.finish_reload(id);
    }

    fn failure(test: &TestBridge, id: PluginId, ticket: u64, first: ClientId, path: &Path) {
        let mut failures = vec![];
        for (i, _) in test.receiver::<PluginInstruction>().try_iter() {
            match i {
                PluginInstruction::PluginFailed {
                    plugin_id,
                    load_id,
                    loading_client,
                    failed_to_load,
                    error,
                    ..
                } => {
                    assert_eq!(
                        (plugin_id, load_id, loading_client, failed_to_load),
                        (id, Some(ticket), Some(first), true)
                    );
                    failures.push(error);
                },
                PluginInstruction::PluginTick(..) => panic!("failed guest loaded"),
                _ => {},
            }
        }
        let [error] = failures.as_slice() else {
            panic!("expected one failure: {failures:?}")
        };
        assert!(
            error.contains(&format!(
                "failed to start the script plugin at '{}'",
                path.display()
            )),
            "{error}"
        );
        assert!(error.contains("(yinz-declare-pane) must appear literally at the top level of the entry file (found a pane, evaluated no pane)"), "{error}");
        assert_eq!(executor_runtime_count(test, id), 0);
        let map = test.bridge.plugin_map.lock().unwrap();
        assert!(map.all_plugin_ids().is_empty());
        assert_eq!(
            map.reload_metadata(id)
                .unwrap()
                .resolved_source_path
                .as_deref(),
            Some(path)
        );
    }

    // Derive the expected identities from actual reads, map entries and
    // worker registrations, never from the factory or consumption events.
    fn read(events: &[Step], serial: usize, path: &Path) -> Input {
        let input = events
            .iter()
            .find_map(|e| match e {
                Selected(n, input) if *n == serial => Some(input.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(input.path, path);
        assert!(input.source.as_ref().unwrap().expired());
        assert!(input.guard.as_ref().unwrap().expired());
        assert!(!source_lock_blocked(
            path.parent().unwrap().parent().unwrap()
        ));
        input
    }

    fn preparation(input: &Input, n: usize, thread: ThreadId) -> [Step; 5] {
        [
            Read(n, thread),
            Resolved,
            Selected(n, input.clone()),
            Prepare(input.clone(), true, thread),
            Prepared(input.clone(), Some(PaneDeclaration::Always), true),
        ]
    }

    fn enqueue(adds: Vec<PluginId>) -> Step {
        Enqueue(Some((Some(true), Some(Surface::Pane), false)), adds)
    }

    fn launch(process: &ProcessId, input: &Input, serial: usize, role: Role) -> [Step; 2] {
        [
            Consume(
                process.clone(),
                role,
                input.path.clone(),
                Some((Some(serial), input.source.clone().unwrap())),
            ),
            Evaluated(process.generation),
        ]
    }

    fn parent_steps(
        parent: &ProcessId,
        input: &Input,
        serial: usize,
        case: Case,
        workers: &[u64],
    ) -> Vec<Step> {
        let g = parent.generation;
        let host = |event| Host(parent.client, g, event);
        let matched = case != Case::Mismatch;
        let mut steps = vec![Factory(serial, input.clone())];
        steps.extend(launch(parent, input, serial, Role::Parent));
        steps.extend([
            host(Report::Initialized),
            Confirm(parent.clone(), BTreeMap::new()),
            host(Report::Describe(serde_json::json!({}))),
            Call(g, "Describe"),
            Confirmed(parent.clone(), matched),
            host(Report::Comparing(true, matched)),
        ]);
        if !matched {
            steps.push(host(Report::Disposed));
            return steps;
        }
        steps.extend([
            host(Report::Matched),
            Capability(g, "render"),
            Discover(parent.clone(), input.clone()),
            host(Report::Names),
            Call(g, "DescribeNames"),
        ]);
        let (raw, result) = if case == Case::Workers {
            (
                vec!["decoy", "zeta", "alpha", "zeta"],
                vec!["zeta", "alpha", "zeta"],
            )
        } else {
            (vec![], vec![])
        };
        steps.push(Names(
            parent.clone(),
            input.clone(),
            raw.into_iter().map(String::from).collect(),
            result.into_iter().map(String::from).collect(),
        ));
        if case == Case::Workers {
            steps.push(Capability(g, "workers"));
            for (offset, name) in ["zeta", "alpha"].into_iter().enumerate() {
                let serial = offset + 2;
                steps.push(Factory(serial, input.clone()));
                steps.push(Spawn(
                    parent.clone(),
                    workers[offset],
                    name.into(),
                    Some((Some(serial), input.source.clone().unwrap())),
                    input.guard.clone(),
                ));
            }
        }
        steps.extend([host(Report::Registered), Call(g, "Load")]);
        steps
    }

    fn worker_steps(parent: &ProcessId, input: &Input, workers: &[u64], events: &mut Vec<Step>) {
        // Only synchronous factory/spawn order is fixed. Project each
        // worker independently of its sibling and the parent's Load.
        for (index, &g) in workers.iter().enumerate() {
            let name = ["zeta", "alpha"][index];
            let worker = ProcessId {
                generation: g,
                ..parent.clone()
            };
            let role = Role::Worker(Worker {
                name: name.to_owned(),
            });
            let mut expected = launch(&worker, input, index + 2, role).to_vec();
            expected.extend([Released(g), Bound(g, name.to_owned())]);
            let mut actual = vec![];
            events.retain(|step| {
                let generation = match step {
                    Consume(id, ..) => id.generation,
                    Evaluated(g) | Released(g) | Bound(g, _) => *g,
                    _ => return true,
                };
                if generation == g {
                    actual.push(step.clone());
                }
                generation != g
            });
            assert_eq!(actual, expected);
        }
    }

    fn observe(
        path: &Path,
        trace: &Trace,
    ) -> (trace::Guard, host::Guard, source_observation::Observation) {
        let guard = trace::observe(path, trace.clone());
        let sink = trace.clone();
        let reports = host::observe(path, move |client, g, _, event| {
            if matches!(
                event,
                Report::Initialized
                    | Report::Describe(_)
                    | Report::Comparing(..)
                    | Report::Matched
                    | Report::Names
                    | Report::Registered
                    | Report::RegistrationSkipped
                    | Report::Disposed
            ) {
                sink.lock().push(Host(client, g, event));
            }
        });
        let sink = trace.clone();
        let source = source_observation::observe(path, move |g, phase| match phase {
            Phase::Ready(_) => {},
            Phase::Evaluated(runtime) => {
                sink.lock().push(Evaluated(g));
                let sink = sink.clone();
                runtime.observe(move |event| {
                    if let yinz_steel::worker::Observation::Stage(
                        "Call",
                        op @ ("Describe" | "DescribeNames" | "Load" | "Unload"),
                    ) = event
                    {
                        sink.lock().push(Call(g, op));
                    }
                    Instant::now()
                });
            },
            Phase::Released => sink.lock().push(Released(g)),
        });
        (guard, reports, source)
    }

    pub(super) fn run(case: Case) {
        let mut test = TestBridge::new();
        let path = test._dirs[0]
            .path()
            .join("plugins/builtins")
            .canonicalize()
            .unwrap()
            .join("stationary.scm");
        let source = match case {
            Case::Mismatch => {
                r#"(define (load config) (error "unexpected guest Load"))"#.to_owned()
            },
            Case::Peers => PANE.to_owned(),
            Case::Workers => format!("{PANE}{WORKERS}"),
        };
        std::fs::write(&path, source).unwrap();
        let run = RunPlugin {
            location: RunPluginLocation::File(path.clone()),
            ..Default::default()
        };
        let config = PluginConfig::from_run_plugin(&run).unwrap();
        assert!(!config.is_shared());
        assert_eq!(config.path, path);
        let id = test.bridge.next_plugin_id();
        assert!(!test.bridge.panes.lock().unwrap().contains(id));
        assert!(test.bridge.all_plugin_ids().is_empty());
        assert!(!test.bridge.load_ids.contains_key(&id));
        let first = ClientId::new(1);
        let clients = if case == Case::Peers {
            vec![first, ClientId::new(2)]
        } else {
            vec![first]
        };
        test.connect(&clients);
        for &client in &clients {
            assert!(test.bridge.senders.session.owns_attachment(client));
            assert!(
                !test.bridge.client_cancellations.lock().unwrap()[&client].load(Ordering::Acquire)
            );
        }

        let trace = Trace::default();
        test.bridge.runner = Arc::new(Recording {
            trace: trace.clone(),
            registry: test.bridge.registry.clone(),
            mismatch: case == Case::Mismatch,
            ..Default::default()
        });
        let _guards = observe(&path, &trace);
        let sends = before_send(&test, id, trace.clone());
        assert_eq!(
            test.bridge
                .load_plugin(
                    &Some(run),
                    None,
                    Size { rows: 5, cols: 20 },
                    None,
                    false,
                    Some(first),
                    shown()
                )
                .unwrap(),
            (id, first)
        );
        let ticket = test.bridge.load_ids[&id];
        let executor = executor_thread(&test, id);
        assert_eq!(sends.load(Ordering::Relaxed), 1);
        assert_ne!(executor, thread::current().id());
        assert!(test.bridge.load_is_current(id, ticket));
        assert_eq!(test.bridge.panes.lock().unwrap().scanned(id), Some(true));
        assert!(additions(&test).is_empty());

        let mut expected = vec![];
        let mut registries = vec![];
        let parents = if case == Case::Mismatch {
            failure(&test, id, ticket, first, &path);
            let steps = trace.lock();
            let failed = steps
                .iter()
                .find_map(|step| match step {
                    Consume(p, Role::Parent, ..) => Some(p.clone()),
                    _ => None,
                })
                .unwrap();
            assert_eq!(
                (failed.plugin, failed.client, failed.path.as_ref()),
                (id, first, Some(&path))
            );
            vec![failed]
        } else {
            let parents: Vec<_> = clients
                .iter()
                .map(|&c| mapped(&test, id, c, &path))
                .collect();
            completion(&mut test, id, ticket, &parents);
            registries = test.bridge.plugin_map.lock().unwrap().all_workers();
            assert_eq!(registries.len(), parents.len());
            parents
        };
        let workers = if case == Case::Workers {
            let registry = &registries[0];
            assert_eq!(registry.parent_generation, parents[0].generation);
            let generations = registry.generations().unwrap();
            assert_eq!(generations.len(), 2);
            assert_ne!(generations[0], generations[1]);
            assert!(!generations.contains(&registry.parent_generation));
            trace.wait_until(
                "both named workers bound",
                rv::remaining(Duration::from_secs(30)),
                |events| {
                    generations
                        .iter()
                        .all(|g| {
                            events
                                .iter()
                                .any(|event| matches!(event, Bound(bound, _) if bound == g))
                        })
                        .then_some(())
                },
            );
            generations
        } else {
            assert!(registries
                .iter()
                .all(|registry| registry.generations().unwrap().is_empty()));
            vec![]
        };
        let mut steps = trace.lock().clone();
        let input = read(&steps, 1, &path);
        worker_steps(&parents[0], &input, &workers, &mut steps);
        expected.extend(preparation(&input, 1, thread::current().id()));
        expected.push(enqueue(vec![id]));
        for (index, parent) in parents.iter().enumerate() {
            expected.push(Loader {
                plugin: id,
                client: parent.client,
                ticket: Some(ticket),
                scanned: Some(true),
                prefetch: Some(input.clone()),
                thread: executor,
            });
            expected.extend(parent_steps(parent, &input, index + 1, case, &workers));
        }
        assert_eq!(steps, expected);

        if case == Case::Peers {
            assert_ne!(parents[0].instance, parents[1].instance);
            assert_ne!(parents[0].generation, parents[1].generation);
            let third = ClientId::new(3);
            assert!(!test
                .bridge
                .connected_clients
                .lock()
                .unwrap()
                .contains(&third));
            assert!(test.bridge.senders.session.owns_attachment(third));
            assert!(!test.bridge.panes.lock().unwrap().pending(id));
            let sends = before_send(&test, id, trace.clone());
            test.bridge.add_client(third).unwrap();
            assert_eq!(executor_thread(&test, id), executor);
            assert_eq!(sends.load(Ordering::Relaxed), 1);
            assert!(test.bridge.load_is_current(id, ticket));
            let attached = mapped(&test, id, third, &path);
            completion(&mut test, id, ticket, std::slice::from_ref(&attached));
            for old in &parents {
                assert_eq!(&mapped(&test, id, old.client, &path), old);
                assert_ne!(old.generation, attached.generation);
                assert_ne!(old.instance, attached.instance);
            }
            assert_eq!(test.bridge.all_plugin_ids().len(), 3);
            registries = test.bridge.plugin_map.lock().unwrap().all_workers();
            assert_eq!(registries.len(), 3);
            let steps = trace.lock().clone();
            let fresh = read(&steps, 2, &path);
            assert_ne!(fresh.source, input.source);
            assert_ne!(fresh.guard, input.guard);
            expected.push(enqueue(vec![]));
            expected.push(Loader {
                plugin: id,
                client: third,
                ticket: None,
                scanned: None,
                prefetch: None,
                thread: executor,
            });
            expected.extend(preparation(&fresh, 2, executor));
            expected.extend(parent_steps(&attached, &fresh, 3, case, &[]));
            assert_eq!(steps, expected);
        }
        assert!(additions(&test).is_empty());
        let pending = test.receiver::<PluginInstruction>();
        let before_cleanup = trace.lock().clone();
        test.bridge.unload_plugin(id).unwrap();
        drop(test);
        for (instruction, _) in pending.try_iter() {
            if let PluginInstruction::PluginFailed { error, .. } = instruction {
                panic!("late failure: {error}");
            }
        }
        assert!(registries
            .iter()
            .all(|registry| registry.generations().unwrap().is_empty()));
        let events = trace.lock();
        assert_eq!(&events[..before_cleanup.len()], before_cleanup);
        for event in &events[before_cleanup.len()..] {
            assert!(
                case != Case::Mismatch
                    && matches!(event, Host(_, _, Report::Disposed) | Call(_, "Unload")),
                "{event:?}"
            );
        }
    }
}

#[test]
fn runner_preparation_lua() {
    let mut test = TestBridge::new();
    let recorder = Arc::new(preparation::Recording::default());
    test.bridge.runner = recorder.clone();
    let id = PluginId::new(1);
    let client = ClientId::new(1);
    test.connect(&[client]);
    let mut context = test.context(1, 1, "");
    context.plugin_config.path.set_extension("lua");
    context.plugin_config.location = RunPluginLocation::File(context.plugin_config.path.clone());
    test.bridge.panes.lock().unwrap().request(id, 1, shown());
    context.pane_ticket = Some(PaneTicket {
        load_id: 1,
        reload: false,
    });
    assert!(context.declare_pane(&test.bridge.senders).unwrap());
    assert!(context.prefetched_source.is_none());
    assert!(test.bridge.panes.lock().unwrap().pending(id));
    assert_eq!(
        test.load(context).unwrap_err().to_string(),
        "Lua plugins are no longer supported; migrate to Steel Scheme"
    );
    assert!(recorder.trace.lock().is_empty());
    assert!(test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .reload_metadata(id)
        .is_some());
}

#[test]
fn runner_preparation_readability() {
    for (source, reload) in [
        ("(yinz-declare-pane #t)", false),
        ("(yinz-declare-pane #t)\n(", false),
        ("(yinz-declare-pane #t)\n(", true),
    ] {
        let mut test = TestBridge::new();
        let id = PluginId::new(1);
        let mut context = test.context(1, 1, source);
        let path = context.plugin_config.path.clone();
        if reload {
            test.bridge.panes.lock().unwrap().reload(id, 1);
        } else {
            test.bridge.panes.lock().unwrap().request(id, 1, shown());
        }
        context.pane_ticket = Some(PaneTicket { load_id: 1, reload });
        let prepared = context.declare_pane(&test.bridge.senders);
        if !source.ends_with('(') {
            let error = prepared.unwrap_err();
            assert_eq!(format!("{error:#}"), format!("failed to start the script plugin at '{}': reading the plugin's pane declaration: line 1: (yinz-declare-pane) takes no arguments", path.display()));
            assert!(test.bridge.panes.lock().unwrap().pending(id));
            continue;
        }
        assert!(prepared.unwrap());
        assert_eq!(context.prefetched_declaration, None);
        assert_eq!(
            context
                .prefetched_source
                .as_ref()
                .unwrap()
                .source
                .as_deref(),
            Some(source)
        );
        {
            let ledger = test.bridge.panes.lock().unwrap();
            assert_eq!(ledger.scanned(id), Some(!reload));
            assert_eq!(
                ledger.surface(id),
                Some(if reload {
                    Surface::Headless
                } else {
                    Surface::Pane
                })
            );
        }
        let error = format!("{:#}", test.load(context).unwrap_err());
        assert!(
            error.contains("UnexpectedEOF") && !error.contains("takes no arguments"),
            "{error}"
        );
    }
}

#[test]
fn runner_preparation_attachment() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let first = test.context(1, 1, SOURCE);
    let path = first.plugin_config.path.clone();
    let second = LoadingContext::new(
        &test.bridge,
        None,
        first.plugin_config.clone(),
        id,
        ClientId::new(2),
        None,
        Size { rows: 5, cols: 20 },
    )
    .unwrap();
    test.load(first).unwrap();
    std::fs::write(
        path,
        SOURCE.replace(
            "(yinz-declare-pane)",
            r#"(yinz-declare-pane-unless "mode" "hidden")"#,
        ),
    )
    .unwrap();
    test.load(second).unwrap();
    assert_eq!(test.bridge.all_plugin_ids().len(), 2);
}

const REFUSAL: &str = "unknown plugin runner \"absent\"";

fn manifest_fixture(dir: &std::path::Path) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("launch"), "").unwrap();
    std::fs::write(
        dir.join("plugin.kdl"),
        "runner \"absent\"\nentrypoint \"launch\"\nworkers \"job\"\nbuild \"never-run\"\n",
    )
    .unwrap();
}

fn manifest_error(test: &mut TestBridge, id: PluginId, expected: &str) -> String {
    manifest_failure(test, id, expected).0
}

fn manifest_failure(
    test: &mut TestBridge,
    id: PluginId,
    expected: &str,
) -> (String, Option<String>) {
    let instructions = test.receiver::<PluginInstruction>();
    let deadline = std::time::Instant::now() + rv::default_timeout();
    loop {
        let (instruction, _) = instructions
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .unwrap();
        if let PluginInstruction::ManifestPrepared(ticket) = instruction {
            test.bridge.manifest_prepared(ticket).unwrap();
            continue;
        }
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
            assert_eq!(plugin_id, id);
            assert!(failed_to_load && error.contains(expected), "{error}");
            test.bridge
                .plugin_failed(id, load_id, generation, instance_id, error.clone(), true)
                .unwrap();
            // A failed declaration retains the retry placement, with no scan or outstanding load.
            assert_eq!(test.bridge.panes.lock().unwrap().scanned(id), None);
            assert!(test.bridge.run_plugin_of_loading_plugin_id(id).is_none());
            assert!(test
                .bridge
                .plugin_map
                .lock()
                .unwrap()
                .get_running_plugin(id, None)
                .is_none());
            let mut toast = None;
            for (instruction, _) in test.receiver::<ScreenInstruction>().try_iter() {
                match instruction {
                    ScreenInstruction::AddPlugin(..) => panic!("manifest published a pane"),
                    ScreenInstruction::PluginNotify {
                        plugin_id, text, ..
                    } if plugin_id == id => {
                        assert!(toast.replace(text).is_none(), "duplicate failure toast");
                    },
                    _ => {},
                }
            }
            return (error, toast);
        }
    }
}

fn load_manifest(test: &mut TestBridge, run: RunPlugin, expected: &str) -> (PluginId, String) {
    let (id, error, _) = show_manifest(test, run, expected);
    (id, error)
}

fn show_manifest(
    test: &mut TestBridge,
    run: RunPlugin,
    expected: &str,
) -> (PluginId, String, Option<String>) {
    let git = matches!(run.location, RunPluginLocation::Git(_));
    let (sender, mut receiver) = tokio::sync::oneshot::channel();
    let PaneRequest::Show(mut show) = shown() else {
        unreachable!()
    };
    show.client_id = Some(ClientId::new(1));
    show.run = RunPluginOrAlias::RunPlugin(run.clone());
    show.completion = Some(yinz_bus::route::NotificationEnd::new(sender));
    let (id, _) = test
        .bridge
        .load_plugin(
            &Some(run),
            None,
            Size::default(),
            None,
            false,
            Some(ClientId::new(1)),
            PaneRequest::Show(show),
        )
        .unwrap();
    let (error, toast) = manifest_failure(test, id, expected);
    let reply = receiver.try_recv().unwrap();
    if git {
        assert_eq!(reply.exit_status, None);
    } else {
        assert_eq!(reply.exit_status, Some(1));
        assert_eq!(reply.error_message.as_deref(), Some(error.as_str()));
    }
    (id, error, toast)
}

#[test]
fn manifest_location_git_toast_shows_runner_failure() {
    use yinz_panes::ui::notification::{notification_lines, notification_width};
    let logs = description::capture();
    let tmp = tempdir().unwrap();
    // Use a local checkout with a managed revision's full path, without fetching anything.
    let root = tmp
        .path()
        .join("plugin-repositories")
        .join("a".repeat(64))
        .join("revisions")
        .join("b".repeat(40));
    let dir = root.join("tools");
    manifest_fixture(&dir);
    let run = RunPlugin {
        location: RunPluginLocation::Git(yinz_types::input::git_plugin::GitPlugin {
            repo: root.to_str().unwrap().into(),
            entrypoint: "tools/plugin.kdl".into(),
            revision: None,
        }),
        ..Default::default()
    };
    let mut test = TestBridge::new();
    test.connect(&[ClientId::new(1)]);
    // The configured names alone exceed all six visible rows at maximum width.
    let names: Vec<_> = (1..=20).map(|i| format!("runner_backend_{i:02}")).collect();
    let mut definitions = names
        .iter()
        .map(|name| format!("{name} \"never\";"))
        .collect::<String>();
    definitions.push_str(r#""a\nReason: ready" "never"; "Team A (50%)" "never";"#);
    let runners =
        yinz_config::config::Config::from_kdl(&format!("plugin_runners {{ {definitions} }}"), None)
            .unwrap()
            .plugin_runners;
    test.bridge.registry = Arc::new(crate::runner_registry::RunnerRegistry(
        runners,
        std::env::vars_os,
    ));
    let path = dir.join("plugin.kdl").canonicalize().unwrap();
    let long_name = "x".repeat(300);
    let long_manifest = format!("runner \"{long_name}\"\nentrypoint \"launch\"\n");
    for (manifest, reason) in [
        (
            "runner \"absent\"\nentrypoint \"launch\"\nworkers \"job\"\n",
            "unknown plugin runner \"absent\"",
        ),
        (
            "runner \"typo\"\nentrypoint \"launch\"\n",
            "unknown plugin runner \"typo\"",
        ),
        (long_manifest.as_str(), "unknown plugin runner \"xxx"),
    ] {
        std::fs::write(dir.join("plugin.kdl"), manifest).unwrap();
        logs.lock().unwrap().clear();
        let (id, error, toast) = show_manifest(&mut test, run.clone(), reason);
        assert!(error.starts_with("[plugin-source:"), "{error}");
        let toast = toast.expect("interactive Git load must report failure after acknowledgement");
        let width = notification_width(&toast, 100).unwrap();
        let visible = notification_lines(&toast, width).join(" ");
        assert!(visible.starts_with(reason), "{visible}");
        assert!(
            visible.contains(&format!("yinz plugins log plugin_{id}")),
            "{visible}"
        );
        assert!(!toast.contains("[plugin-source:"), "{toast}");
        let configured = names.join(", ");
        assert!(!toast.contains(&names[0]), "{toast}");
        let mut details = vec![
            path.to_str().unwrap(),
            &configured,
            r#"a\nReason: ready"#,
            "Team A (50%)",
        ];
        if manifest == long_manifest {
            assert!(!toast.contains(&long_name), "{toast}");
            assert!(visible.contains('…'), "{visible}");
            details.push(&long_name);
        }
        for detail in details {
            assert!(error.contains(detail), "{error}");
            assert!(
                logs.lock()
                    .unwrap()
                    .iter()
                    .any(|line| { line.starts_with("[plugin-source:") && line.contains(detail) }),
                "missing log detail: {detail}"
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn manifest_location_native_identity() {
    use std::os::unix::{ffi::OsStringExt, fs::symlink};
    use yinz_runtime::plugin_location::run_plugin_from_url;
    let mut test = TestBridge::new();
    test.connect(&[ClientId::new(1)]);
    let recorder = Arc::new(preparation::Recording::default());
    test.bridge.runner = recorder.clone();
    let user = tempdir().unwrap();
    test.bridge.user_plugin_dir = Some(user.path().into());
    let [first, other] = [254, 255].map(|byte| {
        user.path()
            .join(std::ffi::OsString::from_vec(vec![b'x', byte]))
    });
    for (dir, alias) in [(&first, "tools"), (&other, "other")] {
        manifest_fixture(dir);
        symlink(dir, user.path().join(alias)).unwrap();
    }
    let urls = ["file:tools", "file:tools/plugin.kdl", "file:other"];
    let mut identities = vec![];
    let mut ids = vec![];
    for (index, url) in urls.iter().enumerate() {
        let run = run_plugin_from_url(url)
            .unwrap()
            .with_configuration(BTreeMap::from([("variant".into(), index.to_string())]));
        test.bridge
            .plugin_aliases
            .lock()
            .unwrap()
            .aliases
            .insert(format!("alias{index}"), run.clone());
        let (id, error) = load_manifest(&mut test, run, REFUSAL);
        let metadata = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .reload_metadata(id)
            .unwrap();
        let selected = if index == 2 { &other } else { &first }
            .join("plugin.kdl")
            .canonicalize()
            .unwrap();
        let marker =
            yinz_plugin_authoring::LogIdentity::manifest(&metadata.config.location, &selected)
                .marker();
        assert!(error.contains(&marker), "{error}");
        assert_eq!(
            test.bridge.plugin_map.lock().unwrap().log_identity(id),
            Some(marker.clone())
        );
        assert_eq!(
            metadata.config.local_manifest_key().unwrap(),
            metadata.data_owner.as_str()
        );
        identities.push((metadata.data_owner, metadata.cache_dir, marker));
        ids.push(id);
    }
    assert_eq!(identities[0], identities[1]);
    assert_ne!(identities[0].0, identities[2].0);
    assert_ne!(identities[0].1, identities[2].1);
    assert_ne!(identities[0].2, identities[2].2);
    for url in &urls[..2] {
        let mut found = test.bridge.get_plugin_ids_for_url(url).unwrap();
        found.sort();
        assert_eq!(found, ids[..2]);
    }
    for (index, id) in ids.iter().enumerate() {
        assert_eq!(
            test.bridge
                .get_plugin_ids_for_url(&format!("alias{index}"))
                .unwrap(),
            vec![*id]
        );
    }
    let (shutdown, _receiver) = tokio::sync::mpsc::channel(1);
    for (index, permission) in [PermissionType::ReadFiles, PermissionType::WriteFiles]
        .into_iter()
        .enumerate()
    {
        test.bridge
            .grant_permissions_to_location(urls[index], vec![permission], shutdown.clone())
            .unwrap();
        let cache = PermissionCache::from_path(test.bridge.permission_cache_path(None).unwrap());
        assert!(cache.check_permissions(identities[1 - index].0.to_string(), &vec![permission]));
        assert!(cache.get_permissions(identities[2].0.to_string()).is_none());
    }
    let cwd = std::env::current_dir().unwrap();
    let local = tempfile::tempdir_in(&cwd).unwrap();
    symlink(&first, local.path().join("linked")).unwrap();
    let local_url = format!(
        "file:{}/linked",
        local.path().strip_prefix(&cwd).unwrap().display()
    );
    let mut found = test.bridge.get_plugin_ids_for_url(&local_url).unwrap();
    found.sort();
    assert_eq!(found, ids[..2]);
    let client = ClientId::new(1);
    let mut inspect = lifecycle_request(
        yinz_types::cli::PluginOperation::Inspect,
        &run_plugin_from_url(urls[0]).unwrap(),
    );
    inspect.target = Some("alias0".into());
    assert!(test
        .bridge
        .plugin_request(inspect.clone(), client)
        .unwrap_err()
        .to_string()
        .contains("ambiguous"));
    inspect.configuration = Some(BTreeMap::from([("variant".into(), "0".into())]));
    let selected = test
        .bridge
        .plugin_request(inspect.clone(), client)
        .unwrap()
        .plugins;
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].id, ids[0]);
    let original =
        url::Url::from_file_path(first.canonicalize().unwrap().join("plugin.kdl")).unwrap();
    assert_eq!(selected[0].location, original.as_str());
    std::fs::remove_file(user.path().join("tools")).unwrap();
    symlink(&other, user.path().join("tools")).unwrap();
    assert_eq!(
        test.bridge.get_plugin_ids_for_url(urls[0]).unwrap(),
        vec![ids[2]]
    );
    assert!(test
        .bridge
        .get_plugin_ids_for_url("alias0")
        .unwrap()
        .is_empty());
    assert!(test
        .bridge
        .plugin_request(inspect.clone(), client)
        .unwrap()
        .plugins
        .is_empty());
    inspect.target = Some(format!("plugin_{}", ids[0]));
    inspect.fallback = None;
    let retained = test.bridge.plugin_request(inspect, client).unwrap().plugins;
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0].location, original.as_str());
    assert!(recorder.trace.lock().is_empty());
}

#[test]
fn manifest_location_long_cache_path() {
    use sha2::{Digest, Sha256};
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("long".repeat(40));
    let mut test = TestBridge::new();
    test.connect(&[ClientId::new(1)]);
    let mut paths = vec![];
    for dir in [root.join("a"), root.join("b")] {
        manifest_fixture(&dir);
    }
    for path in [root.join("a"), root.join("a/plugin.kdl"), root.join("b")] {
        let (id, _) = load_manifest(
            &mut test,
            RunPlugin {
                location: RunPluginLocation::File(path),
                ..Default::default()
            },
            REFUSAL,
        );
        let metadata = test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .reload_metadata(id)
            .unwrap();
        let key = metadata.data_owner.as_str();
        assert!(key.starts_with("yinz-manifest:") && key.len() > 255);
        let digest = Sha256::digest(key.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let expected = crate::test_env::test_paths()
            .cache_dir()
            .join(format!("manifest-{digest}"))
            .join("plugin_cache");
        assert_eq!(metadata.cache_dir, expected);
        std::fs::create_dir_all(&expected).unwrap();
        std::fs::write(expected.join("sentinel"), key).unwrap();
        paths.push(expected);
    }
    assert_eq!(paths[0], paths[1]);
    assert_ne!(paths[0], paths[2]);
    assert_ne!(
        std::fs::read(paths[0].join("sentinel")).unwrap(),
        std::fs::read(paths[2].join("sentinel")).unwrap()
    );
}

#[test]
fn manifest_location_runner_retry_and_git() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("tools");
    manifest_fixture(&dir);
    let mut test = TestBridge::new();
    test.connect(&[ClientId::new(1)]);
    let path = dir.join("plugin.kdl");
    let run = RunPlugin {
        location: RunPluginLocation::File(dir.clone()),
        ..Default::default()
    };
    std::fs::write(&path, "runner \"demo\"\nentrypoint \"launch\"\n").unwrap();
    let (id, error) = load_manifest(&mut test, run.clone(), "unknown plugin runner");
    assert!(
        error.contains("demo") && error.contains("plugin.kdl") && error.contains("(none)"),
        "{error}"
    );
    let mut context = test.context(99, 1, "");
    context.plugin_config = test.bridge.select_plugin(&run).unwrap();
    let runners = yinz_config::config::Config::from_kdl(
        r#"plugin_runners { Demo "never"; alpha "never"; }"#,
        None,
    )
    .unwrap()
    .plugin_runners;
    test.bridge.registry = Arc::new(crate::runner_registry::RunnerRegistry(
        runners,
        std::env::vars_os,
    ));
    assert!(context
        .registry
        .select(&mut context.plugin_config, None)
        .unwrap_err()
        .to_string()
        .contains("(none)"));
    assert!(test
        .load(context)
        .unwrap_err()
        .to_string()
        .contains("(none)"));
    test.bridge.reload_plugin_with_id(id).unwrap();
    manifest_error(&mut test, id, "Demo, alpha");
    std::fs::write(
        &path,
        "runner \"absent\"\nentrypoint \"launch\"\nworkers \"job\"\n",
    )
    .unwrap();
    test.bridge.reload_plugin_with_id(id).unwrap();
    manifest_error(&mut test, id, REFUSAL);
    let git = yinz_types::input::git_plugin::GitPlugin {
        repo: tmp.path().to_str().unwrap().into(),
        entrypoint: "tools/plugin.kdl".into(),
        revision: None,
    };
    let (_, error) = load_manifest(
        &mut test,
        RunPlugin {
            location: RunPluginLocation::Git(git.clone()),
            ..Default::default()
        },
        REFUSAL,
    );
    assert!(error.contains(&git.descriptor()), "{error}");
    std::fs::write(&path, "runner \"missing\"\n").unwrap();
    let (_, error) = load_manifest(&mut test, run, "plugin.kdl");
    assert!(!error.contains("unknown plugin runner") && !error.contains(REFUSAL));
}

#[test]
fn background_reconciliation_splits_steel_sources_across_roots() {
    reconcile_roots(false);
}
#[test]
fn background_reconciliation_splits_manifests_across_roots() {
    reconcile_roots(true);
}
fn reconcile_roots(manifest: bool) {
    let a = tempdir().unwrap();
    let b = tempdir().unwrap();
    let source = |root: &std::path::Path| {
        if manifest {
            yinz_test_support::stage_sdk_peer(root, "idle", "").join("plugin.kdl")
        } else {
            let path = root.join("panel.scm");
            std::fs::write(&path, "(void)").unwrap();
            path
        }
    };
    let first = source(a.path());
    let second = source(b.path());
    let relative = RunPluginOrAlias::RunPlugin(
        yinz_runtime::plugin_location::run_plugin_from_url(if manifest {
            "file:idle/plugin.kdl"
        } else {
            "file:panel.scm"
        })
        .unwrap(),
    );
    let absolute = RunPluginOrAlias::RunPlugin(RunPlugin {
        location: RunPluginLocation::File(first.clone()),
        ..Default::default()
    });
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    test.bridge.user_plugin_dir = Some(a.path().into());
    let old = test.bridge.next_plugin_id();
    test.bridge
        .reconcile_background_plugins([relative.clone()].into(), client)
        .unwrap();
    test.finish_reload(old);

    test.bridge.user_plugin_dir = Some(b.path().into());
    let new = test.bridge.next_plugin_id();
    test.bridge
        .reconcile_background_plugins([absolute.clone(), relative].into(), client)
        .unwrap();
    assert_ne!(test.bridge.next_plugin_id(), new);
    test.finish_reload(new);
    let assert_running = |test: &TestBridge, id, source: &std::path::Path| {
        let map = test.bridge.plugin_map.lock().unwrap();
        assert!(map.get_running_plugin(id, None).is_some(), "{id}");
        assert_eq!(
            map.cached_metadata(id)
                .unwrap()
                .resolved_source_path
                .as_ref(),
            Some(&source.canonicalize().unwrap())
        );
    };
    assert_running(&test, old, &first);
    assert_running(&test, new, &second);

    let next = test.bridge.next_plugin_id();
    for _ in 0..2 {
        test.bridge
            .reconcile_background_plugins([absolute.clone()].into(), client)
            .unwrap();
        assert_running(&test, old, &first);
        assert!(test.bridge.run_plugin_of_plugin_id(new).is_none());
        assert_eq!(test.bridge.next_plugin_id(), next);
    }
}

#[test]
fn background_reconciliation_clears_converged_steel_ids() {
    reconcile_convergence(false);
}
#[test]
fn background_reconciliation_clears_converged_manifest_ids() {
    reconcile_convergence(true);
}
fn reconcile_convergence(manifest: bool) {
    use std::os::unix::fs::symlink;

    let tmp = tempdir().unwrap();
    let (a, b, link) = if manifest {
        for name in ["a", "b"] {
            std::fs::create_dir(tmp.path().join(name)).unwrap();
        }
        let stage = |name| {
            yinz_test_support::stage_sdk_peer(&tmp.path().join(name), "idle", "").join("plugin.kdl")
        };
        (stage("a"), stage("b"), tmp.path().join("link/plugin.kdl"))
    } else {
        let a = tmp.path().join("a.scm");
        let b = tmp.path().join("b.scm");
        let link = tmp.path().join("link.scm");
        std::fs::write(&a, "(void)").unwrap();
        std::fs::write(&b, "(void)").unwrap();
        (a, b, link)
    };
    let symlink_target = |path: &std::path::Path| {
        if manifest {
            path.parent().unwrap().to_owned()
        } else {
            path.to_owned()
        }
    };
    let alias = symlink_target(&link);
    symlink(symlink_target(&a), &alias).unwrap();
    let declaration = |path| {
        RunPluginOrAlias::RunPlugin(RunPlugin {
            location: RunPluginLocation::File(path),
            ..Default::default()
        })
    };
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    let mut desired = std::collections::BTreeSet::from([declaration(link.clone())]);
    let first = test.bridge.next_plugin_id();
    test.bridge
        .reconcile_background_plugins(desired.clone(), client)
        .unwrap();
    test.finish_reload(first);
    let second = test.bridge.next_plugin_id();
    desired.insert(declaration(b.clone()));
    test.bridge
        .reconcile_background_plugins(desired, client)
        .unwrap();
    test.finish_reload(second);

    std::fs::remove_file(&alias).unwrap();
    symlink(symlink_target(&b), &alias).unwrap();
    test.bridge.reload_plugin_with_id(first).unwrap();
    test.finish_reload(first);
    let resolved = b.canonicalize().unwrap();
    for id in [first, second] {
        let map = test.bridge.plugin_map.lock().unwrap();
        assert!(map.get_running_plugin(id, None).is_some());
        assert_eq!(
            map.cached_metadata(id)
                .unwrap()
                .resolved_source_path
                .as_ref()
                .unwrap()
                .canonicalize()
                .unwrap(),
            resolved
        );
    }
    test.bridge
        .reconcile_background_plugins([declaration(b)].into(), client)
        .unwrap();
    test.bridge
        .reconcile_background_plugins(Default::default(), client)
        .unwrap();
    for id in [first, second] {
        assert!(test.bridge.run_plugin_of_plugin_id(id).is_none(), "{id}");
    }
}

#[test]
fn manifest_location_refusal_does_not_redirect_steel_grant() {
    let first = tempdir().unwrap();
    let second = tempdir().unwrap();
    let directory = first.path().join("panel.scm");
    manifest_fixture(&directory);
    let script = second.path().join("panel.scm");
    std::fs::write(&script, "(void)").unwrap();

    let mut test = TestBridge::new();
    test.connect(&[ClientId::new(1)]);
    test.bridge.user_plugin_dir = Some(first.path().into());
    let url = "file:panel.scm";
    let run = yinz_runtime::plugin_location::run_plugin_from_url(url).unwrap();
    let (id, _) = load_manifest(&mut test, run, REFUSAL);
    let manifest_key = test
        .bridge
        .plugin_config_of_plugin_id(id)
        .unwrap()
        .local_manifest_key()
        .unwrap();

    // Keep the failed ID for retry and grant before the Steel file has ever loaded.
    test.bridge.user_plugin_dir = Some(second.path().into());
    let (shutdown, _receiver) = tokio::sync::mpsc::channel(1);
    let permissions = vec![PermissionType::ReadFiles];
    test.bridge
        .grant_permissions_to_location(url, permissions.clone(), shutdown)
        .unwrap();
    let cache = PermissionCache::from_path(test.bridge.permission_cache_path(None).unwrap());
    let steel_key = RunPluginLocation::File(script.canonicalize().unwrap()).to_string();
    let stale_key =
        RunPluginLocation::File(directory.join("plugin.kdl").canonicalize().unwrap()).to_string();
    assert!(cache.check_permissions(steel_key, &permissions));
    assert!(cache.get_permissions(stale_key).is_none());
    assert!(cache.get_permissions(manifest_key).is_none());
}

#[test]
fn manifest_location_background_keeps_independent_missing_steel_retry() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("panel.scm");
    let declaration = RunPluginOrAlias::RunPlugin(RunPlugin {
        location: RunPluginLocation::File(path.clone()),
        ..Default::default()
    });
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    let (steel, _) = test
        .bridge
        .start_background_plugin(declaration.clone(), client, true)
        .unwrap();
    manifest_error(&mut test, steel, "failed to find the plugin");

    manifest_fixture(&path);
    let manifest = test.bridge.next_plugin_id();
    test.bridge
        .reconcile_background_plugins([declaration.clone()].into(), client)
        .unwrap();
    assert_ne!(test.bridge.next_plugin_id(), manifest);
    manifest_error(&mut test, manifest, REFUSAL);

    let next = test.bridge.next_plugin_id();
    test.bridge
        .reconcile_background_plugins([declaration].into(), client)
        .unwrap();
    assert_eq!(test.bridge.next_plugin_id(), next);
    test.bridge
        .reconcile_background_plugins(Default::default(), client)
        .unwrap();
    assert!(test.bridge.run_plugin_of_plugin_id(manifest).is_none());
    assert!(test
        .bridge
        .plugin_config_of_plugin_id(steel)
        .unwrap()
        .manifest
        .is_none());
}

#[test]
fn manifest_location_background_replaces_steel_across_roots() {
    let a = tempdir().unwrap();
    let b = tempdir().unwrap();
    std::fs::write(a.path().join("panel.scm"), "(void)").unwrap();
    manifest_fixture(&b.path().join("panel.scm"));
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    let declarations = |url| {
        std::collections::BTreeSet::from([RunPluginOrAlias::RunPlugin(
            yinz_runtime::plugin_location::run_plugin_from_url(url).unwrap(),
        )])
    };
    test.bridge.user_plugin_dir = Some(a.path().into());
    let old = test.bridge.next_plugin_id();
    test.bridge
        .reconcile_background_plugins(declarations("file:panel.scm"), client)
        .unwrap();
    test.finish_reload(old);
    assert!(test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(old, None)
        .is_some());

    test.bridge.user_plugin_dir = Some(b.path().into());
    let new = test.bridge.next_plugin_id();
    test.bridge
        .reconcile_background_plugins(declarations("file:panel.scm/plugin.kdl"), client)
        .unwrap();
    assert!(test.bridge.run_plugin_of_plugin_id(old).is_none());
    let error = manifest_error(&mut test, new, REFUSAL);
    assert!(
        error.contains(b.path().canonicalize().unwrap().to_str().unwrap()),
        "{error}"
    );
    let next = test.bridge.next_plugin_id();
    test.bridge
        .reconcile_background_plugins(declarations("file:panel.scm"), client)
        .unwrap();
    assert_eq!(test.bridge.next_plugin_id(), next);
}

#[test]
fn manifest_location_failure_markers_follow_attempt_only() {
    use std::os::unix::fs::symlink;
    let logs = description::capture();
    let tmp = tempdir().unwrap();
    let a = tmp.path().join("first");
    let b = tmp.path().join("second");
    let link = tmp.path().join("current");
    manifest_fixture(&a);
    manifest_fixture(&b);
    symlink(&a, &link).unwrap();
    let mut test = TestBridge::new();
    test.connect(&[ClientId::new(1)]);
    let run = RunPlugin {
        location: RunPluginLocation::File(link.clone()),
        ..Default::default()
    };
    let (id, _) = load_manifest(&mut test, run.clone(), REFUSAL);
    let before = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .reload_metadata(id)
        .unwrap();
    std::fs::remove_file(&link).unwrap();
    symlink(&b, &link).unwrap();
    let selected = b.join("plugin.kdl").canonicalize().unwrap();
    let assert_marker = |location, expected: &str, diagnostic: &str| {
        let marker = yinz_plugin_authoring::LogIdentity::manifest(location, &selected).marker();
        let lines = std::mem::take(&mut *logs.lock().unwrap());
        assert!(
            lines.iter().any(|line| line.contains(expected)),
            "{lines:?}"
        );
        assert_eq!(lines.len(), diagnostic.lines().count(), "{lines:?}");
        for line in lines {
            assert!(line.starts_with(&marker), "{line}");
            assert_eq!(line.matches("[plugin-source:").count(), 1, "{line}");
        }
    };
    logs.lock().unwrap().clear();
    test.bridge.reload_plugin_with_id(id).unwrap();
    let error = manifest_error(&mut test, id, REFUSAL);
    assert_marker(&run.location, REFUSAL, &error);
    let after = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .reload_metadata(id)
        .unwrap();
    assert_eq!(before.data_owner, after.data_owner);
    assert_eq!(before.cache_dir, after.cache_dir);
    assert_eq!(
        before.config.local_manifest_key(),
        after.config.local_manifest_key()
    );

    let location = RunPluginLocation::Git(yinz_types::input::git_plugin::GitPlugin {
        repo: tmp.path().to_str().unwrap().into(),
        entrypoint: "second/plugin.kdl".into(),
        revision: None,
    });
    let (_, error) = load_manifest(
        &mut test,
        RunPlugin {
            location: location.clone(),
            ..Default::default()
        },
        REFUSAL,
    );
    assert_marker(&location, REFUSAL, &error);

    std::fs::write(&selected, "runner \"missing\"\n").unwrap();
    test.bridge.reload_plugin_with_id(id).unwrap();
    let error = manifest_error(&mut test, id, "read manifest");
    assert!(error.lines().count() > 1);
    assert_marker(&run.location, "read manifest", &error);
}

#[test]
fn manifest_location_background_and_lazy_overlay() {
    for name in ["tools", "tools/plugin.kdl"] {
        let tmp = tempdir().unwrap();
        manifest_fixture(&tmp.path().join("tools"));
        let mut test = TestBridge::new();
        let client = ClientId::new(1);
        test.connect(&[client]);
        test.bridge.site_plugin_dir = Some(tmp.path().into());
        let config = yinz_config::config::Config::from_kdl(
            &format!(
                r#"plugins {{ panel location="file:{name}"; }}
overlay_tab_plugins {{ panel; "file:absent.wasm"; }}"#
            ),
            None,
        )
        .unwrap();
        let saved =
            yinz_config::config::Config::from_kdl(&config.to_string(false).unwrap(), None).unwrap();
        let tabs = saved.resolved_overlay_tab_plugins().unwrap();
        let run = |index: usize| {
            yinz_runtime::plugin_location::run_plugin_from_url(&tabs[index].location).unwrap()
        };
        *test.bridge.plugin_aliases.lock().unwrap() = saved.plugins.clone();
        let id = test.bridge.next_plugin_id();
        let alias = yinz_types::input::layout::PluginAlias::new("panel", &None, None);
        test.bridge
            .reconcile_background_plugins(
                std::collections::BTreeSet::from([RunPluginOrAlias::Alias(alias)]),
                client,
            )
            .unwrap();
        manifest_error(&mut test, id, REFUSAL);
        load_manifest(&mut test, run(0), REFUSAL);
        load_manifest(&mut test, run(1), "Failed to resolve plugin");
    }
}

#[test]
fn manifest_location_pending_grant_retains_selected_identity() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let client = ClientId::new(1);
    let context = test.context(1, 1, "(void)");
    test.load(context).unwrap();
    // Exercise cache identity with a prompt-capable Steel fixture under a manifest key.
    let root = tempdir().unwrap();
    let link = root.path().join("alias");
    let first = root.path().join("a");
    let other = root.path().join("b");
    manifest_fixture(&first);
    manifest_fixture(&other);
    std::os::unix::fs::symlink(&first, &link).unwrap();
    let url = format!("file:{}", link.display());
    let select = || {
        PluginConfig::from_run_plugin(
            &yinz_runtime::plugin_location::run_plugin_from_url(&url).unwrap(),
        )
        .unwrap()
    };
    let key = select().local_manifest_key().unwrap();
    {
        let mut map = test.bridge.plugin_map.lock().unwrap();
        let (plugin, subscriptions) = map
            .get_running_plugin_and_subscriptions(id, client)
            .unwrap();
        plugin.lock().unwrap().env_mut().plugin_config = select();
        map.insert(id, client, plugin, subscriptions);
    }
    let (shutdown, _rx) = tokio::sync::mpsc::channel(1);
    test.bridge
        .request_permissions(
            id,
            test.instance_id(id, client),
            client,
            vec![PermissionType::ReadFiles],
            shutdown.clone(),
        )
        .unwrap();
    let token = *test.bridge.permission_requests.keys().next().unwrap();
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&other, &link).unwrap();
    let file = root.path().join("permissions.kdl");
    test.bridge
        .answer_permissions(
            token,
            PermissionStatus::Granted,
            Some(file.clone()),
            shutdown,
        )
        .unwrap();
    let cache = PermissionCache::from_path(file);
    assert!(cache.check_permissions(key, &vec![PermissionType::ReadFiles]));
    assert!(cache
        .get_permissions(select().local_manifest_key().unwrap())
        .is_none());
}

#[test]
fn manifest_log_retained_caller_tracks_site_changes_and_clear() {
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    let context = test.peer_context(1, 1, "ready");
    test.load(context).unwrap();
    let caller = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(PluginId::new(1), Some(client))
        .unwrap();
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    caller.lock().unwrap().env_mut().plugin_cwd = root.clone();
    let log = root.join("log");
    let mut aliases = PluginAliases::default();
    aliases.aliases.insert(
        "example".into(),
        yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(
            "file:tools",
            Some(root.clone()),
        )
        .unwrap(),
    );
    let mut markers = vec![];
    for site in [Some(root.join("a")), Some(root.join("b")), None] {
        if let Some(dir) = &site {
            manifest_fixture(&dir.join("tools"));
            let path = dir.join("tools/plugin.kdl");
            markers.push(
                yinz_plugin_authoring::LogIdentity::manifest(
                    &RunPluginLocation::File(path.clone()),
                    &path,
                )
                .marker(),
            );
            std::fs::write(&log, markers.join("\n")).unwrap();
        }
        let user = Some(root.join("empty"));
        test.bridge
            .set_log_selection(&aliases, user.clone(), site.clone());
        test.bridge
            .reconfigure(client, None, None, None, None, user)
            .unwrap();
        for target in ["example", "./tools", "./tools/plugin.kdl"] {
            let lines = caller.lock().unwrap().env().test_log_lines(target, &log);
            if site.is_some() {
                assert_eq!(lines.unwrap(), markers.last().unwrap().clone() + "\n");
            } else {
                assert!(lines.is_err());
            }
        }
    }
}

#[test]
fn manifest_location_plain_inspect_only_redirects_manifests() {
    use yinz_types::cli::PluginOperation::Inspect;
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let [user, site] = ["user", "site"].map(|dir| root.join(dir));
    test.bridge.user_plugin_dir = Some(user.clone());
    test.bridge.site_plugin_dir = Some(site.clone());
    for (id, dir) in [(1, &user), (2, &site)] {
        std::fs::create_dir(dir).unwrap();
        let path = dir.join("keys.scm");
        std::fs::write(&path, SOURCE).unwrap();
        let mut context = test.context(id, 1, SOURCE);
        context.plugin_config = PluginConfig::from_run_plugin(&RunPlugin {
            location: RunPluginLocation::File(path),
            ..Default::default()
        })
        .unwrap();
        test.load(context).unwrap();
    }
    let plain = |target: &str| {
        let run = RunPlugin {
            location: RunPluginLocation::File(root.join(target)),
            ..Default::default()
        };
        let mut request = lifecycle_request(Inspect, &run);
        request.target = Some(target.into());
        request
    };
    assert!(test
        .bridge
        .plugin_request(plain("./keys.scm"), client)
        .unwrap()
        .plugins
        .is_empty());
    manifest_fixture(&site.join("tools.scm"));
    let run = RunPlugin {
        location: RunPluginLocation::File(site.join("tools.scm")),
        ..Default::default()
    };
    let (id, _) = load_manifest(&mut test, run, REFUSAL);
    let request = plain("./tools.scm");
    let key = request.fallback.as_ref().unwrap().location.clone();
    let selected = test.bridge.plugin_request(request, client).unwrap().plugins;
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].id, id);
    assert!(!test.bridge.resolved_plugin_locations.contains_key(&key));
}

#[test]
fn manifest_location_inspect_scheme_link_uses_fresh_canonical_keys() {
    use yinz_types::cli::PluginOperation::Inspect;
    for target in ["alias", "file:link.scm"] {
        let mut test = TestBridge::new();
        let client = ClientId::new(1);
        test.connect(&[client]);
        let root = test._dirs[0].path().canonicalize().unwrap();
        for id in [1, 2] {
            let context = test.context(id, 1, SOURCE);
            test.load(context).unwrap();
        }
        let link = root.join("link.scm");
        for id in [1, 2] {
            let file = root.join(format!("{id}.scm"));
            std::os::unix::fs::symlink(&file, &link).unwrap();
            let run = yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(
                "file:link.scm",
                Some(root.clone()),
            )
            .unwrap();
            let mut request = lifecycle_request(Inspect, &run);
            request.target = Some(target.into());
            let selected = test.bridge.plugin_request(request, client).unwrap().plugins;
            assert_eq!(selected.len(), 1);
            assert_eq!(selected[0].id, PluginId::new(id));
            assert_eq!(
                selected[0].location,
                url::Url::from_file_path(file).unwrap().as_str()
            );
            std::fs::remove_file(&link).unwrap();
        }
    }
}

#[test]
fn manifest_location_inspect_native_scheme_retarget_avoids_plain_link_cache() {
    use std::os::unix::{ffi::OsStrExt, fs::symlink};
    use yinz_types::cli::PluginOperation::Inspect;

    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    let root = test._dirs[0].path().canonicalize().unwrap();
    let link = root.join("link.scm");
    let first = root.join("1.scm");
    let context = test.peer_context(1, 1, "ready");
    test.load(context).unwrap();
    symlink(&first, &link).unwrap();
    let mut run = RunPlugin {
        location: RunPluginLocation::File(link.clone()),
        ..Default::default()
    };
    let mut plain = lifecycle_request(Inspect, &run);
    plain.target = Some(link.to_str().unwrap().into());
    let selected = test.bridge.plugin_request(plain, client).unwrap().plugins;
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].id, PluginId::new(1));

    let directory = root.join(std::ffi::OsStr::from_bytes(b"\xff"));
    match std::fs::create_dir(&directory) {
        Ok(()) => {},
        // Filesystems such as APFS require valid UTF-8 in entry names.
        Err(error) if matches!(error.raw_os_error(), Some(libc::EILSEQ | libc::EINVAL)) => return,
        Err(error) => panic!("creating {directory:?}: {error}"),
    }
    let native = directory.join("2.scm");
    std::fs::write(&native, SOURCE).unwrap();
    std::fs::remove_file(&link).unwrap();
    symlink(&native, &link).unwrap();
    // Both Inspect requests carry the UTF-8 declaration in place of the native File.
    run.declared_path = Some(link.clone());
    let requests = ["alias".to_owned(), format!("file:{}", link.display())].map(|target| {
        let mut request = lifecycle_request(Inspect, &run);
        request.target = Some(target);
        request
    });
    for request in &requests {
        let selected = test.bridge.plugin_request(request.clone(), client).unwrap();
        assert!(selected.plugins.is_empty(), "{:?}", selected.plugins);
    }

    // Inspect can report a selected source before its worker starts.
    test.bridge.loading_plugins.insert((
        PluginId::new(2),
        RunPlugin {
            location: RunPluginLocation::File(native.clone()),
            ..Default::default()
        },
    ));
    for request in requests {
        let selected = test.bridge.plugin_request(request, client).unwrap().plugins;
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].id, PluginId::new(2));
        assert_eq!(selected[0].state, yinz_types::cli::PluginState::Loading);
        assert_eq!(
            selected[0].location,
            url::Url::from_file_path(&native).unwrap().as_str()
        );
    }
    assert_eq!(
        test.bridge.resolved_plugin_locations[&run.location],
        RunPluginLocation::File(first)
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "manifest_runner.rs"]
pub(super) mod manifest_runner;

#[test]
fn manifest_runner_test_callers_follow_only_their_own_session_registry() {
    let mut test = TestBridge::new();
    let other = TestBridge::new();
    test.bridge.replace_registry(Default::default());
    let context = test.peer_context(1, 1, "ready");
    let queued = context.registry.clone();
    let id = context.plugin_id;
    let (tx, rx) = mpsc::sync_channel(1);
    assert!(test.bridge.plugin_executor.execute_for_plugin_tagged(
        id,
        "inspect test registries",
        false,
        move |senders, map, clients| {
            let loader = PluginLoader::new(context, senders, map, clients);
            tx.send(loader.role_envs().map(|env| env.current_registry))
                .unwrap();
        }
    ));
    let handles = rx
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap();
    let snapshot = handles[0].lock().unwrap().clone();
    test.bridge.replace_registry(Default::default());
    for handle in handles {
        assert!(Arc::ptr_eq(&handle.lock().unwrap(), &test.bridge.registry));
        assert!(!Arc::ptr_eq(&handle, &other.bridge.current_registry));
    }
    assert!(Arc::ptr_eq(&snapshot, &queued));
    assert!(!Arc::ptr_eq(&snapshot, &test.bridge.registry));
    test.wait_for_executor(id);
}

#[test]
fn reconfigure_during_initialization_reaches_each_client_at_same_version() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let primary = ClientId::new(1);
    let peer = ClientId::new(2);
    test.connect(&[primary, peer]);
    test.bridge
        .reconfigure(
            primary,
            Some(configured_keybinds(InputMode::Locked)),
            Some(InputMode::Locked),
            None,
            None,
            None,
        )
        .unwrap();
    test.bridge
        .reconfigure(
            peer,
            Some(configured_keybinds(InputMode::Pane)),
            Some(InputMode::Pane),
            None,
            None,
            None,
        )
        .unwrap();
    let context = test.peer_context(1, 1, "ready");
    let held = HeldLoad::start(&test, context);
    held.finish().0.unwrap();
    let running = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(peer))
        .unwrap();
    let running = running.lock().unwrap();
    assert_eq!(running.env().default_mode, InputMode::Pane);
    assert_eq!(running.env().keybinds, configured_keybinds(InputMode::Pane));
}
