use super::*;
use std::sync::mpsc::{self, Receiver, SyncSender};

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
        assert!(test.bridge.plugin_executor.execute_for_plugin_tagged(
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
        ));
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
    assert!(test.bridge.plugin_executor.execute_for_plugin_tagged(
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
    ));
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
        assert_eq!(*env.keybinds, configured_keybinds(InputMode::Locked));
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
            assert_eq!(*env.keybinds, configured_keybinds(mode));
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
        assert_eq!(*env.keybinds, configured_keybinds(InputMode::Locked));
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
    assert_eq!(*plugin.env().keybinds, Keybinds::default());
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
        *plugin.env().keybinds,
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
        assert!(test.bridge.plugin_executor.execute_for_plugin_tagged(
            id,
            "initial load after attachment",
            false,
            move |senders, map, clients| {
                *observed.lock() =
                    Some(PluginLoader::new(context, senders, map, clients).start_plugin());
            },
        ));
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

/// Whichever way a detached creator's departure interleaves with a load that already shares its
/// attachment token, the plugin keeps running until a client attaches and takes its place.
#[test]
fn a_detached_creator_leaves_its_plugins_running_whenever_it_goes() {
    let id = PluginId::new(1);
    let creator = ClientId::new(1);
    let client = ClientId::new(2);
    for departure in ["before the load", "during the load", "after the load"] {
        let mut test = TestBridge::new();
        test.bridge.reserve_client(creator);
        let context = test.peer_context(1, 1, "ready");
        test.bridge.start_detached(creator);
        assert!(!test.bridge.client_is_connected(&creator));
        if departure == "before the load" {
            test.bridge.remove_client(creator);
        }
        let held = HeldLoad::start(&test, context);
        if departure == "during the load" {
            test.bridge.remove_client(creator);
        }
        let (loaded, runtimes) = held.finish();
        loaded.unwrap();
        assert_eq!(runtimes, 1, "{departure}");
        if departure == "after the load" {
            test.bridge.remove_client(creator);
        }
        test.settle(id);
        assert!(
            test.bridge
                .plugin_map
                .lock()
                .unwrap()
                .has_available_instance(id),
            "{departure}"
        );
        assert_eq!(test.bridge.all_plugin_ids(), [(id, creator)], "{departure}");

        // Once a client has its own instance, the next cleanup retires the creator's.
        let other = ClientId::new(3);
        test.connect(&[client, other]);
        let attachment = test.peer_context(1, 2, "ready");
        test.load(attachment).unwrap();
        test.bridge.remove_client(other);
        test.settle(id);
        assert_eq!(test.bridge.all_plugin_ids(), [(id, client)], "{departure}");
        test.bridge.unload_plugin(id).unwrap();
        test.settle(id);
    }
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
fn permission_answer_keeps_events_cached_until_every_client_is_initialized() {
    let mut test = TestBridge::new();
    let id = PluginId::new(1);
    let first = ClientId::new(1);
    let second = ClientId::new(2);
    test.connect(&[first, second]);
    let context = test.peer_context(1, 1, "ready");
    test.load(context).unwrap();
    test.interactive_permissions(id, first);
    let context = test.peer_context(1, 2, "ready");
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
    test.interactive_permissions(id, second);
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
    let context = test.peer_context(1, 1, "ready");
    let cache_key = context.plugin_config.local_manifest_key().unwrap();
    test.load(context).unwrap();
    test.interactive_permissions(id, first);
    let context = test.peer_context(1, 2, "ready");
    test.bridge.loading_plugins.insert((id, run_plugin()));
    let held = HeldLoad::start(test, context);
    let instance = test.instance_id(id, first);
    if let Some(cache) = cache {
        let mut granted = PermissionCache::from_path(cache.to_path_buf());
        granted.grant(cache_key, vec![PermissionType::RunCommands]);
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
        *plugin.lock().unwrap().env().keybinds,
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
    let mut context = test.peer_context(99, 1, "idle");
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
fn background_reconciliation_splits_manifests_across_roots() {
    let a = tempdir().unwrap();
    let b = tempdir().unwrap();
    let source = |root: &std::path::Path| {
        yinz_test_support::stage_sdk_peer(root, "idle", "").join("plugin.kdl")
    };
    let first = source(a.path());
    let second = source(b.path());
    let relative = RunPluginOrAlias::RunPlugin(
        yinz_runtime::plugin_location::run_plugin_from_url("file:idle/plugin.kdl").unwrap(),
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
fn background_reconciliation_clears_converged_manifest_ids() {
    use std::os::unix::fs::symlink;

    let tmp = tempdir().unwrap();
    let (a, b, link) = {
        for name in ["a", "b"] {
            std::fs::create_dir(tmp.path().join(name)).unwrap();
        }
        let stage = |name| {
            yinz_test_support::stage_sdk_peer(&tmp.path().join(name), "idle", "").join("plugin.kdl")
        };
        (stage("a"), stage("b"), tmp.path().join("link/plugin.kdl"))
    };
    let symlink_target = |path: &std::path::Path| path.parent().unwrap().to_owned();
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
    // Reapplying the new target must keep both live instances. If the
    // declaration still points at the old target, reconciliation retires
    // the reloaded instance even though its plugin is still configured.
    for id in [first, second] {
        assert!(test.bridge.run_plugin_of_plugin_id(id).is_some(), "{id}");
    }
    test.bridge
        .reconcile_background_plugins(Default::default(), client)
        .unwrap();
    for id in [first, second] {
        assert!(test.bridge.run_plugin_of_plugin_id(id).is_none(), "{id}");
    }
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
    let context = test.peer_context(1, 1, "idle");
    test.load(context).unwrap();
    test.interactive_permissions(id, client);
    // Exercise cache identity with a test instance under a manifest key.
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
    for dir in [&user, &site] {
        std::fs::create_dir(dir).unwrap();
        let path = dir.join("keys.scm");
        std::fs::write(&path, "(void)").unwrap();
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
        .err()
        .unwrap()
        .to_string()
        .contains("plugin.kdl"));
    manifest_fixture(&site.join("tools"));
    let run = RunPlugin {
        location: RunPluginLocation::File(site.join("tools")),
        ..Default::default()
    };
    let (id, _) = load_manifest(&mut test, run, REFUSAL);
    let request = plain("./tools");
    let selected = test.bridge.plugin_request(request, client).unwrap().plugins;
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].id, id);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "manifest_runner.rs"]
pub(super) mod manifest_runner;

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
    assert_eq!(
        *running.env().keybinds,
        configured_keybinds(InputMode::Pane)
    );
}
mod description {
    use super::*;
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
    pub(super) fn capture() -> &'static Mutex<Vec<String>> {
        static START: std::sync::Once = std::sync::Once::new();
        START.call_once(|| {
            log::set_logger(&LOG).unwrap();
            log::set_max_level(log::LevelFilter::Info);
        });
        &LOG.0
    }
}
