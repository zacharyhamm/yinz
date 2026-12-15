use super::*;
use crate::plugin_process::{describe_observation as discovery, source_observation as source};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Instant,
};
use yinz_test_support::Watched;

fn fixture(mode: &str, pane: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::copy(
        std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap(),
        root.join("peer"),
    )
    .unwrap();
    write(&root, mode, pane);
    (dir, root)
}

fn write(root: &Path, mode: &str, pane: &str) {
    fs::write(
        root.join("plugin.kdl"),
        format!(
            "runner \"exec\"\ncommand \"./peer\" \"manifest-{mode}\" \"one argument\"\n{pane}\n"
        ),
    )
    .unwrap();
}
fn calls(root: &Path) -> String {
    fs::read_to_string(root.join("calls")).unwrap()
}
fn run(root: &Path) -> RunPlugin {
    RunPlugin {
        location: RunPluginLocation::File(root.into()),
        ..Default::default()
    }
}
fn start(test: &mut TestBridge, run: RunPlugin) -> PluginId {
    let client = ClientId::new(1);
    test.connect(&[client]);
    let PaneRequest::Show(mut show) = shown() else {
        unreachable!()
    };
    show.run = RunPluginOrAlias::RunPlugin(run.clone());
    let (id, _) = test
        .bridge
        .load_plugin(
            &Some(run),
            None,
            Size { rows: 5, cols: 40 },
            None,
            false,
            Some(client),
            PaneRequest::Show(show),
        )
        .unwrap();
    let instructions = test.receiver::<PluginInstruction>();
    let deadline = Instant::now() + rv::default_timeout();
    loop {
        match instructions
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
            .0
        {
            PluginInstruction::PluginFailed { error, .. } => panic!("{error}"),
            PluginInstruction::PluginTick(pid, _, generation) => {
                assert_eq!(pid, id);
                test.bridge
                    .plugin_tick(pid, generation, tokio::sync::mpsc::channel(1).0);
            },
            PluginInstruction::ApplyCachedEvents { plugin_ids, .. } if plugin_ids.contains(&id) => {
                break
            },
            _ => {},
        }
    }
    test.finish_reload(id);
    id
}

fn update(test: &mut TestBridge, id: PluginId) {
    test.bridge
        .update_plugins(
            vec![(
                Some(id),
                Some(ClientId::new(1)),
                Event::ConfigWasWrittenToDisk,
            )],
            tokio::sync::mpsc::channel(1).0,
        )
        .unwrap();
    test.settle(id);
}

#[test]
fn manifest_runner_panes_and_initial_ticket() {
    for (mode, pane, view, visible) in [
        ("pane", "pane", "on", true),
        ("pane", "", "on", false),
        (
            "describe",
            r#"pane unless="view" value="off""#,
            "off",
            false,
        ),
        ("describe", r#"pane unless="view" value="off""#, "on", true),
    ] {
        let (_dir, root) = fixture(mode, pane);
        let mut test = TestBridge::new();
        let next = test.bridge.next_plugin_id();
        let panes = test.bridge.panes.clone();
        let screen = test.receiver::<ScreenInstruction>();
        let publication = Arc::new(OnceLock::new());
        let observed = publication.clone();
        let _hook = test.bridge.plugin_executor.before_load(next, move || {
            let declared = panes.try_lock().unwrap().scanned(next);
            let added = screen
                .try_iter()
                .any(|(i, _)| matches!(i,ScreenInstruction::AddPlugin(r) if r.plugin_id==next));
            observed.set((declared, added)).unwrap();
        });
        let id = start(
            &mut test,
            run(&root).with_configuration(BTreeMap::from([("view".into(), view.into())])),
        );
        assert_eq!(publication.get(), Some(&(Some(visible), visible)));
        assert_eq!(
            frames(&mut test, id).contains(&"size one argument".into()),
            visible
        );
        update(&mut test, id);
        test.bridge
            .resize_plugin(id, 60, 10, tokio::sync::mpsc::channel(1).0)
            .unwrap();
        test.settle(id);
        let log = calls(&root);
        assert!(
            log.contains(&format!("load {visible}"))
                && log.contains("tick")
                && log.contains("ConfigWasWrittenToDisk"),
            "{log}"
        );
        assert_eq!(log.contains("render"), visible, "{log}");
        assert_eq!(log.contains("describe"), mode == "describe");
    }
}

#[test]
fn manifest_runner_prepared_peers_and_attachment() {
    let (_dir, root) = fixture("pane", "pane");
    let mut test = TestBridge::new();
    let id = test.bridge.next_plugin_id();
    test.connect(&[ClientId::new(1), ClientId::new(2)]);
    let path = root.join("plugin.kdl");
    let _guard = source::observe(&path.clone(), move |_, phase| {
        if matches!(phase, source::Phase::Ready(_)) {
            fs::write(
                &path,
                "runner \"exec\"\ncommand \"./peer\" \"manifest-pane\" \"new\"\n",
            )
            .unwrap();
        }
    });
    test.bridge
        .load_plugin(
            &Some(run(&root)),
            None,
            Size { rows: 5, cols: 40 },
            None,
            false,
            Some(ClientId::new(1)),
            shown(),
        )
        .unwrap();
    test.finish_reload(id);
    assert_eq!(calls(&root).matches("init one argument").count(), 2);
    let context = LoadingContext::new(
        &test.bridge,
        None,
        test.bridge.select_plugin(&run(&root)).unwrap(),
        id,
        ClientId::new(3),
        None,
        Size::default(),
    )
    .unwrap();
    assert!(format!("{:#}", test.load(context).unwrap_err()).contains("declaration changed"));
    assert!(!calls(&root).contains("init new"));
}

#[test]
fn manifest_runner_rejects_before_load() {
    for (mode, pane, reason) in [
        ("no-render", "pane", "lacks capability render"),
        ("describe-false", "pane", "disagrees"),
        ("describe", "", "disagrees"),
        ("describe-bad", "pane", "boolean"),
        ("describe-host", "pane", "forbidden HostCall"),
        ("init-host", "pane", "forbidden HostCall"),
    ] {
        let (_dir, root) = fixture(mode, pane);
        let mut test = TestBridge::new();
        let mut context = test.context(1, 1, if pane.is_empty() { "" } else { SOURCE });
        context.plugin_config = test.bridge.select_plugin(&run(&root)).unwrap();
        let generation = Arc::new(OnceLock::new());
        let observed = generation.clone();
        let _guard = source::observe(&root.join("plugin.kdl"), move |g, phase| {
            if matches!(phase, source::Phase::Ready(_)) {
                observed.set(g).unwrap();
            }
        });
        let error = format!("{:#}", test.load(context).unwrap_err());
        assert!(
            error.contains(reason) && error.contains("exec"),
            "{mode}: {error}"
        );
        assert!(!calls(&root).contains("load"));
        assert!(matches!(
            crate::test_env::notification(
                *generation.get().unwrap(),
                ClientId::new(1),
                Event::InputReceived
            ),
            PluginInstruction::PluginEvent(..)
        ));
        assert!(test
            .bridge
            .plugin_map
            .lock()
            .unwrap()
            .running_plugins()
            .is_empty());
    }
}

#[test]
fn manifest_runner_grants() {
    let (_dir, root) = fixture(
        "grants",
        "permissions \"ReadApplicationState\" \"ReadFiles\"",
    );
    let mut test = TestBridge::new();
    let path = test.bridge.permission_cache_path(None).unwrap();
    let grant = |test: &mut TestBridge| {
        test.bridge
            .grant_permissions_to_location(
                &format!("file:{}", root.display()),
                vec![PermissionType::ChangeApplicationState],
                tokio::sync::mpsc::channel(1).0,
            )
            .unwrap()
    };
    grant(&mut test);
    let prior = fs::read(&path).unwrap();
    let id = start(&mut test, run(&root));
    let log = calls(&root);
    for answer in ["read Granted", "empty Granted", "mixed Denied"] {
        assert_eq!(
            log.matches(&format!("answer {answer} 1")).count(),
            1,
            "{log}"
        );
    }
    assert!(log.contains(
        "'CloseFocus' requires 'ChangeApplicationState'; request it with RequestPluginPermissions"
    ));
    assert_eq!(fs::read(path).unwrap(), prior);
    grant(&mut test);
    assert!(test.bridge.permission_requests.is_empty());
    assert!(!test
        .receiver::<ScreenInstruction>()
        .try_iter()
        .any(|(i, _)| matches!(i, ScreenInstruction::RequestPluginPermissions(..))));
    let host = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .instance_hosts()
        .into_iter()
        .find(|(p, _, _)| *p == id)
        .unwrap()
        .2;
    assert_eq!(
        host.permissions(),
        Some(HashSet::from([
            PermissionType::ReadApplicationState,
            PermissionType::ReadFiles
        ]))
    );
}

#[test]
fn manifest_runner_background_symlink_keeps_instance() {
    let (_dir, root) = fixture("pane", "");
    let links = tempdir().unwrap();
    let alias = links.path().join("alias");
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    let declaration = RunPluginOrAlias::RunPlugin(run(&alias.join("plugin.kdl")));
    let declarations = || std::collections::BTreeSet::from([declaration.clone()]);
    let mut test = TestBridge::new();
    let client = ClientId::new(1);
    test.connect(&[client]);
    let id = test.bridge.next_plugin_id();
    test.bridge
        .reconcile_background_plugins(declarations(), client)
        .unwrap();
    test.finish_reload(id);
    let instance = test.instance_id(id, client);
    let next = test.bridge.next_plugin_id();
    test.bridge
        .reconcile_background_plugins(declarations(), client)
        .unwrap();
    assert_eq!(test.bridge.next_plugin_id(), next);
    assert_eq!(test.instance_id(id, client), instance);

    // Explicit reload must still follow the selected spelling to a new physical root.
    let (_replacement, replacement) = fixture("pane", "");
    fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&replacement, &alias).unwrap();
    // Inspect the server FIFO before load completes and before ApplyCachedEvents
    // can publish B. A generic RebindKeys here would reconcile A against B.
    let server = test.receiver::<ServerInstruction>();
    let (tx, rx) = std::sync::mpsc::channel();
    let _probe = discovery::observe(&alias.join("plugin.kdl"), move |_, _, _, event| {
        if event == discovery::Event::Initialized {
            let resets: Vec<_> = server
                .try_iter()
                .filter_map(|(instruction, _)| match instruction {
                    ServerInstruction::ResetManifestKeybinds(pid) => Some(pid),
                    ServerInstruction::RebindKeys {
                        plugin_id: Some(pid),
                        ..
                    } if pid == id => panic!("full reconfiguration during reload"),
                    _ => None,
                })
                .collect();
            tx.send(resets).unwrap();
        }
    });
    test.bridge.reload_plugin_with_id(id).unwrap();
    assert_eq!(rx.recv_timeout(rv::default_timeout()).unwrap(), [id]);
    test.finish_reload(id);
    assert!(calls(&replacement).contains("init one argument"));
    assert_ne!(test.instance_id(id, client), instance);
    test.bridge.unload_plugin(id).unwrap();
    test.bridge
        .reconcile_background_plugins(declarations(), client)
        .unwrap();
    assert_eq!(test.bridge.next_plugin_id(), next);
}

#[test]
fn manifest_runner_fallback_headless_hook_keeps_the_firing_client() {
    use yinz_types::input::hooks::{HookPoint, Hooks};

    let (_dir, root) = fixture("hook", "");
    let mut test = TestBridge::new();
    let first = ClientId::new(1);
    let second = ClientId::new(2);
    test.connect(&[first, second]);
    test.bridge.user_plugin_dir = Some(root.parent().unwrap().to_owned());
    let url = format!("file:{}", root.file_name().unwrap().to_str().unwrap());
    let run = yinz_runtime::plugin_location::run_plugin_from_url(&url)
        .unwrap()
        .with_configuration(BTreeMap::from([("shared".into(), "true".into())]));
    let point = HookPoint::PaneExit;
    let hooks = Hooks::from_data(BTreeMap::from([(point, RunPluginOrAlias::RunPlugin(run))]));
    let bus = crate::Bus::new(vec![], None, None, None, None, None, None, None);
    let fire = |bridge: &mut PluginBridge, client, pane| {
        crate::run_hook(
            point,
            None,
            crate::HookFiring::Headless(crate::HookPayload::PaneExit {
                pane_id: crate::TerminalId::new(pane),
                exit_code: Some(0),
                cwd: None,
                command: None,
                held: false,
            }),
            client,
            &hooks,
            bridge,
            &bus,
            &Default::default(),
            &tokio::sync::mpsc::channel(1).0,
        );
    };

    // A second client fires once during startup and once with the shared hook live.
    let id = test.bridge.next_plugin_id();
    test.bridge.plugin_executor.register_plugin(id);
    let release = test.hold_executor(id);
    fire(&mut test.bridge, first, 7);
    fire(&mut test.bridge, second, 8);
    release.send(()).unwrap();
    test.finish_reload(id);
    fire(&mut test.bridge, second, 9);
    test.settle(id);
    let log = calls(&root);
    assert_eq!(test.bridge.all_plugin_ids(), [(id, first)]);
    assert_eq!(log.matches("init ").count(), 1, "{log}");
    assert_eq!(
        log.lines()
            .filter(|line| line.starts_with("hook "))
            .collect::<Vec<_>>(),
        ["hook 1", "hook 2", "hook 2"],
        "{log}"
    );
}

#[test]
fn manifest_runner_focus_publishes_site_then_user_on_reload() {
    let (_dir, root) = fixture("pane", "pane");
    let site = root.join("site");
    let user = root.join("user");
    let install = |base: &Path| {
        let tools = base.join("tools");
        fs::create_dir_all(&tools).unwrap();
        fs::copy(root.join("peer"), tools.join("peer")).unwrap();
        write(&tools, "pane", "pane");
        tools.join("plugin.kdl")
    };
    let mut test = TestBridge::new();
    test.bridge.user_plugin_dir = Some(user.clone());
    test.bridge.site_plugin_dir = Some(site.clone());
    let screen = test.receiver::<ScreenInstruction>();
    test.bridge.publish_plugin_search_directories().unwrap();
    assert!(screen.try_iter().any(|(i, _)| matches!(i,
        ScreenInstruction::PluginSearchDirectories(dirs) if dirs == [user.clone(), site.clone()]
    )));
    let declared = root.join("cwd/tools");
    let site_file = install(&site);
    let id = start(
        &mut test,
        RunPlugin {
            relative_path: Some("tools".into()),
            ..run(&declared)
        },
    );
    let published = || {
        screen
            .try_iter()
            .filter_map(|(i, _)| match i {
                ScreenInstruction::ManifestIdentity(pid, path) if pid == id => Some(path),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(published(), [site_file]);

    let user_file = install(&user);
    test.bridge.reload_plugin_with_id(id).unwrap();
    test.finish_reload(id);
    assert_eq!(published(), [user_file]);
    let config = test.bridge.plugin_config_of_plugin_id(id).unwrap();
    assert_eq!(config.path, declared);
    assert_eq!(config.relative_path, Some("tools".into()));
}

#[test]
fn manifest_runner_directory_identity_on_reload_and_attachment() {
    let (_dir, root) = fixture("pane", "pane");
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    for _ in 0..2 {
        test.bridge.reload_plugin_with_id(id).unwrap();
        test.finish_reload(id);
        let config = test.bridge.plugin_config_of_plugin_id(id).unwrap();
        assert_eq!(
            config.location,
            RunPluginLocation::File(root.join("plugin.kdl"))
        );
        assert_eq!(config.path, root);
    }
    let second = ClientId::new(2);
    test.bridge.add_client(second).unwrap();
    test.finish_reload(id);
    assert!(test.bridge.plugin_map.lock().unwrap().contains(id, second));
    // Each peer validates Initialize.location against its physical root before logging.
    assert_eq!(calls(&root).matches("init one argument").count(), 4);
}

#[test]
fn manifest_runner_configured_and_git() {
    let (dir, root) = fixture("pane", "");
    let mut test = TestBridge::new();
    fs::write(root.join("entry.data"), "input").unwrap();
    fs::write(
        root.join("plugin.kdl"),
        "runner \"example\"\nentrypoint \"entry.data\"\npane\n",
    )
    .unwrap();
    let config = format!(
        r#"plugin_runners {{ example "{}" "manifest-configured" "configured label"; }}"#,
        root.join("peer").display()
    );
    let table = yinz_config::config::Config::from_kdl(&config, None)
        .unwrap()
        .plugin_runners;
    test.bridge.registry = Arc::new(crate::runner_registry::RunnerRegistry(
        table,
        std::env::vars_os,
    ));
    let git = RunPlugin {
        location: RunPluginLocation::Git(yinz_types::input::git_plugin::GitPlugin {
            repo: dir.path().to_str().unwrap().into(),
            entrypoint: "plugin.kdl".into(),
            revision: None,
        }),
        ..Default::default()
    };
    let id = start(&mut test, git);
    assert!(frames(&mut test, id).contains(&"size configured label".into()));
    let map = test.bridge.plugin_map.lock().unwrap();
    let metadata = map.reload_metadata(id).unwrap();
    assert_eq!(
        metadata
            .config
            .repository_root
            .unwrap()
            .canonicalize()
            .unwrap(),
        root
    );
    let host = map.instance_hosts().pop().unwrap().2;
    assert!(host.fixed_grants);
    assert_eq!(host.permissions(), Some(HashSet::new()));
}

#[test]
fn manifest_runner_directed_and_broadcast_pipes() {
    for cached in [false, true] {
        let (_dir, root) = fixture("pane", "");
        let mut test = TestBridge::new();
        let id = start(&mut test, run(&root));
        let (_other, peer) = fixture("pipe", "");
        let shutdown = tokio::sync::mpsc::channel(1).0;
        for (name, directed, mixed) in [
            ("direct", true, false),
            ("skip", false, false),
            ("mixed", false, true),
        ] {
            let mut ids = vec![id];
            if mixed {
                ids.push(start(&mut test, run(&peer)));
            }
            if cached {
                for &id in &ids {
                    test.bridge.cache_plugin_events(id);
                }
            }
            test.bridge
                .pipe_messages(
                    vec![(
                        directed.then_some(id),
                        None,
                        PipeMessage::new(
                            PipeSource::Cli(name.into()),
                            name,
                            &None,
                            &None,
                            directed,
                        ),
                    )],
                    shutdown.clone(),
                    None,
                )
                .unwrap();
            if cached {
                assert!(test.pipe_outcomes().is_empty());
                test.bridge
                    .apply_cached_events(ids.clone(), true, shutdown.clone())
                    .unwrap();
            }
            for &id in &ids {
                test.settle(id);
            }
            let mut results = test.pipe_outcomes();
            assert_eq!(results.len(), 1, "{results:?}");
            let (stream, result) = results.pop().unwrap();
            assert_eq!(stream, name);
            if directed {
                let error = result.unwrap_err();
                for part in [
                    format!("plugin {id}"),
                    "exec".into(),
                    "script".into(),
                    "lacks capability pipe".into(),
                ] {
                    assert!(error.contains(&part), "{error}");
                }
            } else {
                result.unwrap();
            }
            for id in ids {
                assert!(!test.bridge.pending_pipes.has_recipient(id));
            }
        }
        assert!(!calls(&root).lines().any(|l| l == "pipe"));
        assert_eq!(calls(&peer).lines().filter(|l| *l == "pipe").count(), 1);
    }
}

const REGISTRATION_GRANTS: &str =
    r#"permissions "InterceptInput" "Reconfigure" "ChangeApplicationState""#;

#[test]
fn manifest_runner_reload_releases_registrations_before_replacement() {
    use discovery::Event::{Disposed, Initialized};
    let grants = REGISTRATION_GRANTS;
    let (_dir, root) = fixture("register-old", grants);
    let mut test = TestBridge::new();
    let id = test.bridge.next_plugin_id();
    let screen = test.receiver::<ScreenInstruction>();
    let server = test.receiver::<ServerInstruction>();
    let registrations = move || {
        let mut messages = vec![];
        for (instruction, _) in screen.try_iter() {
            match instruction {
                ScreenInstruction::InterceptKeyPresses(pid, _) if pid == id => {
                    messages.push("intercept".to_owned())
                },
                ScreenInstruction::SetPluginRegexHighlights {
                    plugin_id,
                    highlights,
                    ..
                } if plugin_id == id => messages.push(highlights[0].pattern.clone()),
                ScreenInstruction::ClearKeyPressesIntercepts(pid, None) if pid == id => {
                    messages.push("release".into())
                },
                ScreenInstruction::ClearAllPluginHighlights(pid) if pid == id => {
                    messages.push("clear".into())
                },
                ScreenInstruction::PluginUnloaded(pid) if pid == id => {
                    panic!("lost retained identity")
                },
                _ => {},
            }
        }
        for (instruction, _) in server.try_iter() {
            match instruction {
                ServerInstruction::ResetManifestKeybinds(pid) if pid == id => {
                    messages.push("reset".into())
                },
                ServerInstruction::RebindKeys {
                    plugin_id: Some(pid),
                    keys_to_rebind,
                    ..
                } if pid == id => {
                    assert!(!keys_to_rebind.is_empty());
                    messages.push("bind".into());
                },
                _ => {},
            }
        }
        messages
    };
    let registrations = Arc::new(registrations);
    let phases = Arc::new(Mutex::new(Vec::new()));
    let observed = phases.clone();
    let drain = registrations.clone();
    let _probe = discovery::observe(&root.join("plugin.kdl"), move |_, _, _, event| {
        if matches!(event, Disposed | Initialized) {
            observed.lock().unwrap().push((event, drain()));
        }
    });
    assert_eq!(start(&mut test, run(&root)), id);
    assert_eq!(
        std::mem::take(&mut *phases.lock().unwrap()),
        [(Initialized, vec![])]
    );
    assert_eq!(registrations(), ["intercept", "old", "bind"]);
    for (mode, permissions) in [("pane", ""), ("register-new", grants)] {
        write(&root, mode, permissions);
        test.bridge.reload_plugin_with_id(id).unwrap();
        test.finish_reload(id);
        // The two destination queues are drained synchronously at each guest boundary.
        assert_eq!(
            std::mem::take(&mut *phases.lock().unwrap()),
            [
                (Disposed, vec![]),
                (
                    Initialized,
                    vec!["release".into(), "clear".into(), "reset".into()]
                ),
            ]
        );
        let expected = if permissions.is_empty() {
            vec![]
        } else {
            vec!["intercept", "new", "bind"]
        };
        assert_eq!(registrations(), expected);
    }
}

#[test]
fn manifest_runner_cleanup_attempts_and_replacement() {
    for (reload, interrupt, mode) in [
        (false, false, "pane"),
        (false, true, "pane"),
        (true, true, "pane"),
        (true, false, "pane"),
        (false, false, "hang"),
    ] {
        let (_dir, root) = fixture(mode, "pane\npermissions \"ReadFiles\"");
        let mut test = TestBridge::new();
        let path = root.join("plugin.kdl");
        let events = Watched::new(Vec::new());
        let trace = events.clone();
        let _probe = discovery::observe(&path, move |_, generation, _, event| {
            trace.lock().push((generation, event))
        });
        let process = Arc::new(OnceLock::new());
        let observed = process.clone();
        let _guard = source::observe(&path, move |generation, phase| {
            if let source::Phase::Ready(w) = phase {
                let _ = observed.set((generation, w.interruption_handle(), w.reaped_status()));
            }
        });
        let id = start(&mut test, run(&root));
        let (old, handle, status) = process.get().unwrap();
        let client = ClientId::new(1);
        let notification =
            crate::test_env::notification(*old, client, Event::ConfigWasWrittenToDisk);
        let PluginInstruction::PluginReply(_, _, _, event, reply) = notification else {
            panic!()
        };
        if interrupt {
            handle.interrupt();
        }
        if reload {
            write(&root, "pipe", "permissions \"ReadApplicationState\"");
            test.bridge.reload_plugin_with_id(id).unwrap();
            test.finish_reload(id);
        } else {
            test.bridge.unload_plugin(id).unwrap();
        }
        use discovery::Event::*;
        events.wait_until("old runner disposed", rv::default_timeout(), |log| {
            log.contains(&(*old, Disposed)).then_some(())
        });
        assert!(status().is_some());
        assert!(reply.claim().is_none());
        let attempts: Vec<_> = events
            .lock()
            .iter()
            .filter_map(|(g, e)| match e {
                CleanupAttempt(s) if g == old => Some(*s),
                _ => None,
            })
            .collect();
        if interrupt {
            assert!(attempts.is_empty());
        } else {
            assert_eq!(attempts, ["BeforeClose", "Unload"]);
        }
        let log = calls(&root);
        assert_eq!(
            log.matches("unload").count(),
            usize::from(!interrupt),
            "{log}"
        );
        if !interrupt {
            assert!(log.contains("BeforeClose"), "{log}");
        }
        if mode == "hang" {
            use std::os::unix::process::ExitStatusExt;
            assert!(status().unwrap().signal().is_some());
            assert!(!log.contains("cancel"));
        }
        if reload {
            let log = events.lock();
            let disposed = log.iter().position(|(_, e)| *e == Disposed).unwrap();
            let current = log[disposed + 1..]
                .iter()
                .find_map(|(g, e)| (g != old && *e == Registered).then_some(*g))
                .expect("replacement registered after disposal");
            drop(log);
            assert_eq!(test.bridge.panes.lock().unwrap().scanned(id), Some(false));
            let host = test
                .bridge
                .plugin_map
                .lock()
                .unwrap()
                .instance_hosts()
                .pop()
                .unwrap()
                .2;
            assert_eq!(
                host.permissions(),
                Some(HashSet::from([PermissionType::ReadApplicationState]))
            );
            let shutdown = tokio::sync::mpsc::channel(1).0;
            test.bridge
                .plugin_replies(
                    id,
                    *old,
                    vec![(client, event, Some(reply))],
                    shutdown.clone(),
                )
                .unwrap();
            // A retired mailbox cannot be claimed. Exercise generation filtering
            // independently, with the same subscribed event and no claim token.
            let deliver = |test: &mut TestBridge, generation| {
                test.bridge
                    .plugin_event(
                        id,
                        generation,
                        vec![(client, Event::ConfigWasWrittenToDisk)],
                        shutdown.clone(),
                    )
                    .unwrap();
                test.settle(id);
            };
            test.bridge.plugin_tick(id, *old, shutdown.clone());
            deliver(&mut test, *old);
            assert!(!calls(&root).contains("ConfigWasWrittenToDisk"));
            deliver(&mut test, current);
            assert_eq!(calls(&root).matches("ConfigWasWrittenToDisk").count(), 1);
            test.pipe(id, "replacement");
            test.settle(id);
            assert_eq!(test.pipe_acknowledgements(), ["replacement"]);
            assert!(calls(&root).contains("pipe"));
        }
    }
}

#[test]
fn manifest_runner_failed_load_releases_intercept() {
    let (_dir, root) = fixture("register-load-crash", REGISTRATION_GRANTS);
    let mut test = TestBridge::new();
    let mut context = test.context(1, 1, "");
    context.plugin_config = test.bridge.select_plugin(&run(&root)).unwrap();
    assert!(test.load(context).is_err());
    let screen = test.receiver::<ScreenInstruction>();
    let actions: Vec<_> = screen
        .try_iter()
        .filter_map(|(i, _)| match i {
            ScreenInstruction::InterceptKeyPresses(_, _) => Some("intercept"),
            ScreenInstruction::ClearKeyPressesIntercepts(_, None) => Some("release"),
            _ => None,
        })
        .collect();
    assert_eq!(actions, ["intercept", "release"]);
}

#[test]
fn manifest_runner_failure_preserves_healthy_and_replacement_registrations() {
    let (_dir, root) = fixture("register-crash", REGISTRATION_GRANTS);
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    let first = ClientId::new(1);
    let second = ClientId::new(2);
    test.bridge.add_client(second).unwrap();
    test.finish_reload(id);
    let healthy = test.instance_id(id, second);
    let screen = test.receiver::<ScreenInstruction>();
    let server = test.receiver::<ServerInstruction>();
    let clients: Vec<_> = screen
        .try_iter()
        .filter_map(|(i, _)| match i {
            ScreenInstruction::InterceptKeyPresses(pid, client) if pid == id => Some(client),
            _ => None,
        })
        .collect();
    assert_eq!(clients, [first, second]);
    update(&mut test, id);
    let (generation, instance, error) = test
        .receiver::<PluginInstruction>()
        .try_iter()
        .find_map(|(i, _)| match i {
            PluginInstruction::PluginFailed {
                generation: Some(g),
                instance_id: Some(instance),
                error,
                ..
            } => Some((g, instance, error)),
            _ => None,
        })
        .expect("first client's crash");
    let report = |test: &mut TestBridge| {
        test.bridge
            .plugin_failed(
                id,
                None,
                Some(generation),
                Some(instance),
                error.clone(),
                false,
            )
            .unwrap()
    };
    report(&mut test);
    test.settle(id);
    let clears = || {
        screen
            .try_iter()
            .filter_map(|(i, _)| match i {
                ScreenInstruction::ClearKeyPressesIntercepts(pid, client) if pid == id => {
                    Some(client)
                },
                ScreenInstruction::ClearAllPluginHighlights(pid) if pid == id => {
                    panic!("cleared live highlights")
                },
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(clears(), [Some(first)]);
    assert_eq!(test.instance_id(id, second), healthy);
    assert!(!server
        .try_iter()
        .any(|(i, _)| matches!(i, ServerInstruction::ResetManifestKeybinds(pid) if pid == id)));

    test.bridge.reload_plugin_with_id(id).unwrap();
    test.finish_reload(id);
    assert_ne!(test.instance_id(id, first), instance);
    screen.try_iter().for_each(drop);
    server.try_iter().for_each(drop);
    report(&mut test);
    assert!(clears().is_empty());
    assert!(!server
        .try_iter()
        .any(|(i, _)| matches!(i, ServerInstruction::ResetManifestKeybinds(pid) if pid == id)));
}

#[test]
fn manifest_runner_failed_update_is_retired() {
    for mode in ["crash", "timeout"] {
        let (_dir, root) = fixture(&format!("register-{mode}"), REGISTRATION_GRANTS);
        let mut test = TestBridge::new();
        let process = Arc::new(OnceLock::new());
        let observed = process.clone();
        let expire = Arc::new(AtomicBool::new(false));
        let armed = expire.clone();
        let _guard = source::observe(&root.join("plugin.kdl"), move |g, phase| {
            if let source::Phase::Ready(w) = phase {
                assert!(observed
                    .set((g, w.interruption_handle(), w.reaped_status()))
                    .is_ok());
                let armed = armed.clone();
                let expired = AtomicBool::new(false);
                w.observe(move |event| {
                    if armed.load(Ordering::Acquire)
                        && matches!(event, yinz_steel::worker::Observation::Read)
                    {
                        expired.store(true, Ordering::Release);
                    }
                    Instant::now()
                        + if expired.load(Ordering::Acquire) {
                            Duration::from_secs(31)
                        } else {
                            Duration::ZERO
                        }
                });
            }
        });
        let id = start(
            &mut test,
            run(&root).with_configuration(BTreeMap::from([("shared".into(), "true".into())])),
        );
        let (g, handle, status) = process.get().unwrap();
        let instance = test.instance_id(id, ClientId::new(1));
        // The shared guest also intercepts on behalf of a non-owner before it fails.
        let second = ClientId::new(2);
        test.bridge.add_client(second).unwrap();
        test.bridge
            .update_plugins(
                vec![(
                    Some(id),
                    Some(second),
                    Event::Key(yinz_types::keys::KeyWithModifier::new(
                        yinz_types::keys::BareKey::Char('k'),
                    )),
                )],
                tokio::sync::mpsc::channel(1).0,
            )
            .unwrap();
        test.settle(id);
        expire.store(mode == "timeout", Ordering::Release);
        update(&mut test, id);
        let failure = test
            .receiver::<PluginInstruction>()
            .try_iter()
            .find_map(|(i, _)| match i {
                PluginInstruction::PluginFailed {
                    plugin_id,
                    generation,
                    instance_id,
                    error,
                    failed_to_load: false,
                    ..
                } => {
                    assert_eq!(
                        (plugin_id, generation, instance_id),
                        (id, Some(*g), Some(instance))
                    );
                    Some(error)
                },
                _ => None,
            })
            .expect("update failure");
        if mode == "timeout" {
            assert!(failure.contains("deadline"), "{failure}");
        }
        assert!(handle.process_stopped() && status().is_some());
        test.bridge
            .plugin_failed(id, None, Some(*g), Some(instance), failure, false)
            .unwrap();
        test.settle(id);
        let mut released = vec![];
        for (instruction, _) in test.receiver::<ScreenInstruction>().try_iter() {
            match instruction {
                ScreenInstruction::InterceptKeyPresses(pid, client) if pid == id => {
                    released.push(if client == second { "peer" } else { "owner" })
                },
                ScreenInstruction::ClearKeyPressesIntercepts(pid, None) if pid == id => {
                    released.push("all clients")
                },
                ScreenInstruction::ClearAllPluginHighlights(pid) if pid == id => {
                    released.push("highlights")
                },
                ScreenInstruction::PluginUnloaded(pid) if pid == id => {
                    panic!("lost retry identity")
                },
                _ => {},
            }
        }
        assert_eq!(released, ["owner", "peer", "all clients", "highlights"]);
        assert!(test
            .receiver::<ServerInstruction>()
            .try_iter()
            .any(|(i, _)| matches!(i, ServerInstruction::ResetManifestKeybinds(pid) if pid == id)));
        update(&mut test, id);
        test.pipe(id, "retired");
        test.settle(id);
        assert_eq!(test.pipe_failures(), ["retired"]);
        let log = calls(&root);
        assert_eq!(log.matches("ConfigWasWrittenToDisk").count(), 1, "{log}");
        assert!(!log.contains("unload"));
    }
}

#[test]
fn manifest_runner_missing_build_output_is_not_launchable() {
    let (_dir, root) = fixture("pane", "");
    fs::write(
        root.join("plugin.kdl"),
        r#"runner "exec"
command "./missing"
build "./peer" "manifest-pane" "build"
"#,
    )
    .unwrap();
    let mut test = TestBridge::new();
    let mut context = test.context(1, 1, "");
    context.plugin_config = test.bridge.select_plugin(&run(&root)).unwrap();
    let error = format!("{:#}", test.load(context).unwrap_err());
    assert!(
        error.contains("existing regular file") && error.contains("missing"),
        "{error}"
    );
    assert!(!root.join("calls").exists());
}

#[test]
fn manifest_runner_registration_requires_ready_capabilities() {
    use yinz_types::{command_palette::Command, data::PluginCommand};
    let (_dir, root) = fixture(
        "pane",
        "permissions \"ReadApplicationState\" \"RunCommands\"",
    );
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    let running = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, None)
        .unwrap();
    let mut instance = running.lock().unwrap();
    for (command, capability) in [
        (
            PluginCommand::CommandPalette(Command::Register {
                id: "action".into(),
                title: "Action".into(),
                registration: "test".into(),
                static_actions: true,
            }),
            "palette",
        ),
        (
            PluginCommand::HttpAssets {
                prefix: "/".into(),
                directory: "static".into(),
            },
            "web",
        ),
    ] {
        let error = crate::yinz_exports::run_plugin_command(instance.env_mut(), command)
            .err()
            .unwrap();
        assert!(
            format!("{error:#}").contains(&format!("lacks capability {capability}")),
            "{error:#}"
        );
    }
}

#[test]
fn manifest_runner_provider_registration_and_disposal() {
    use yinz_types::{agent::provider::provider, project_provider::providers};
    let project = || providers().into_iter().find(|p| p.id == "peer-project");
    for (shared, granted) in [(true, true), (false, true), (true, false)] {
        let permissions = if granted {
            r#"permissions "RunCommands""#
        } else {
            ""
        };
        let (_dir, root) = fixture("providers", permissions);
        let mut test = TestBridge::new();
        let events = Watched::new(Vec::new());
        let trace = events.clone();
        let _probe =
            discovery::observe(&root.join("plugin.kdl"), move |_, generation, _, event| {
                trace.lock().push((generation, event))
            });
        let plugin =
            run(&root).with_configuration(BTreeMap::from([("shared".into(), shared.to_string())]));
        let id = start(&mut test, plugin);
        let log = calls(&root);
        if shared && granted {
            assert!(
                log.contains("agent registered") && log.contains("project registered"),
                "{log}"
            );
            assert!(provider("peer-agent").is_some());
            let owner = project().unwrap();
            assert_eq!(owner.plugin_id, id.get());
            assert!(
                log.contains(&format!(
                    "init one argument {} {}\n",
                    id.get(),
                    owner.generation
                )),
                "{log}"
            );
            test.bridge.unload_plugin(id).unwrap();
            events.wait_until(
                "provider generation disposed",
                rv::default_timeout(),
                |log| {
                    log.contains(&(owner.generation, discovery::Event::Disposed))
                        .then_some(())
                },
            );
        } else {
            for (label, command) in [
                ("agent", "RegisterAgentProvider"),
                ("project", "RegisterProjectProvider"),
            ] {
                let reason = if granted {
                    format!("{label} provider plugins require shared true in their configuration")
                } else {
                    format!("'{command}' requires 'RunCommands'; add \"RunCommands\" to permissions in plugin.kdl and reload the plugin")
                };
                assert!(
                    log.lines()
                        .any(|line| line == format!("{label} denied: {reason}")),
                    "{log}"
                );
            }
        }
        assert!(provider("peer-agent").is_none());
        assert!(project().is_none());
    }
}
