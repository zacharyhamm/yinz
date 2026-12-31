use crate::background_worker::{Message, Workers, POST_OVERHEAD};
use crate::plugin_process::preparation_observation as prep;
use std::os::unix::net::UnixDatagram;
use std::sync::atomic::Ordering;

use super::*;
use crate::plugin_process::{describe_observation as discovery, source_observation as source};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Instant,
};
use yinz_bus::plugins::CommandCaller;
use yinz_test_support::Watched;

#[path = "delivery_baseline.rs"]
mod delivery_baseline;
#[path = "mixed_release.rs"]
mod mixed_release;

// Pin the expected current SDK selection independently of the registry.
fn sdk_revisions() -> Vec<(u16, u16)> {
    [1, 5]
        .into_iter()
        .chain(7..=19)
        .chain(30..=36)
        .chain(40..=42)
        .chain(100..=165)
        .chain(300..=365)
        .chain(1000..=1302)
        .chain(2000..=2302)
        .chain(3000..=3302)
        .map(|id| {
            (
                id,
                if matches!(id, 5 | 14..=17 | 105 | 160 | 305 | 360 | 1170 | 2170 | 2171) {
                    2
                } else {
                    1
                },
            )
        })
        .collect()
}

fn fixture(mode: &str, pane: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let runner = std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap();
    yinz_test_support::link_executable(Path::new(&runner), &root.join("peer"));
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
    start_clients(test, run, &[ClientId::new(1)])
}

fn start_clients(test: &mut TestBridge, run: RunPlugin, clients: &[ClientId]) -> PluginId {
    let client = clients[0];
    test.connect(clients);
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
    finish_manifest(test, id);
    id
}

pub(in super::super) fn finish_manifest(test: &mut TestBridge, id: PluginId) {
    let instructions = test.receiver::<PluginInstruction>();
    let deadline = Instant::now() + rv::default_timeout();
    loop {
        match instructions
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
            .0
        {
            PluginInstruction::ManifestPrepared(ticket) => {
                test.bridge.manifest_prepared(ticket).unwrap()
            },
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
        let config = test.bridge.select_plugin(&run(&root)).unwrap();
        let context = test.selected_context(1, ClientId::new(1), config, !pane.is_empty());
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
    let expected = r#"'CloseFocus' requires 'ChangeApplicationState'; add "ChangeApplicationState" to permissions in plugin.kdl and reload the plugin"#;
    assert!(log.lines().any(|line| line == expected), "{log}");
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
    let next = test.bridge.next_plugin_id();
    fire(&mut test.bridge, second, 8);
    release.send(()).unwrap();
    assert_eq!(
        test.bridge.next_plugin_id(),
        next,
        "the second firing must reuse the instance still loading"
    );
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
    let logs = description::capture();
    let (dir, root) = fixture("pane", "");
    let mut test = TestBridge::new();
    fs::write(root.join("entry.data"), "input").unwrap();
    fs::write(
        root.join("plugin.kdl"),
        "runner \"example\"\nentrypoint \"entry.data\"\npane\nworkers \"first\"\n",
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
    let workers = registry(&test);
    let (g, _, _) = workers.worker_state("first");
    workers.barrier(g);
    assert!(worker_log(&root, g).contains("init configured label"));
    let entry = root.join("entry.data");
    let stderr = format!(
        r#"[example:{}] [generation={g}] [worker="first"] [stderr] configured worker ready"#,
        entry.display()
    );
    {
        let lines = logs.lock().unwrap().clone();
        assert!(
            lines.iter().any(|line| line.contains(&stderr)),
            "{stderr} {lines:?}"
        );
    }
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
    check_directed_and_broadcast_pipes("pane");
}

fn check_directed_and_broadcast_pipes(unsupported: &str) {
    for cached in [false, true] {
        let (_dir, root) = fixture(unsupported, "");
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
        assert_running(&status(&mut test, id));
    }
}

fn reexec_with_postcard(force_json: bool) -> bool {
    use yinz_plugin_protocol::postcard::{FORCE_JSON, TEST_POSTCARD};
    yinz_test_support::reexec_test_with(|cmd| {
        cmd.env_remove(TEST_POSTCARD);
        if force_json {
            cmd.env(FORCE_JSON, "1");
        } else {
            cmd.env_remove(FORCE_JSON);
        }
    })
}

#[test]
fn postcard_unsupported_directed_and_broadcast_pipes() {
    if reexec_with_postcard(false) {
        return;
    }
    check_directed_and_broadcast_pipes("postcard-no-pipe");
}

#[test]
fn postcard_missing_pane_or_child_messages_prevent_load() {
    if reexec_with_postcard(false) {
        return;
    }
    for (mode, declaration, cap, expected) in [
        ("postcard-no-render", "pane", "render", "init\ndescribe\n"),
        ("postcard-no-event", "workers \"echo\"", "workers", "init\n"),
        (
            "postcard-no-message",
            "workers \"echo\"",
            "workers",
            "init\n",
        ),
    ] {
        let (_dir, root) = fixture(mode, declaration);
        let mut test = TestBridge::new();
        let config = test.bridge.select_plugin(&run(&root)).unwrap();
        let context = test.selected_context(1, ClientId::new(1), config, declaration == "pane");
        let error = format!("{:#}", test.load(context).unwrap_err());
        assert!(
            error.contains(&format!("lacks capability {cap}")),
            "{mode}: {error}"
        );
        assert_eq!(calls(&root), expected);
    }
    let (_dir, root) = fixture("postcard-pane", "pane");
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    assert!(frames(&mut test, id).contains(&"size ready".into()));
}

#[test]
fn postcard_mixed_release_live_codec_log_on_reload() {
    check_live_codec_log(false);
}

#[test]
fn postcard_mixed_release_live_codec_log_when_json_forced() {
    check_live_codec_log(true);
}

fn check_live_codec_log(force_json: bool) {
    if reexec_with_postcard(force_json) {
        let selected = if force_json {
            "json/1"
        } else {
            "yinz-postcard/1"
        };
        println!("parent + echo worker json/1 → {selected} → json/1, replies echo/next/echo, retired claims rejected");
        return;
    }
    capture_history();
    let (_dir, root) = fixture("workers", "workers \"echo\"");
    let path = root.join("plugin.kdl");
    let original = fs::read(&path).unwrap();
    let selections = Arc::new(Mutex::new(HashMap::new()));
    let observed = selections.clone();
    let _guard = source::observe(&path, move |generation, phase| {
        if let source::Phase::Ready(runtime) = phase {
            observed
                .lock()
                .unwrap()
                .insert(generation, runtime.selected_revisions());
        }
    });
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    let generations = |test: &TestBridge| {
        let workers = registry(test);
        (workers.parent_generation, workers.worker_state("echo").0)
    };
    let worker_reply = |test: &TestBridge, job: &str, expected: &str| {
        let workers = registry(test);
        let instructions = test.receiver::<PluginInstruction>();
        post(&workers, "echo", job);
        workers.barrier(workers.worker_state("echo").0);
        let end = Instant::now() + rv::default_timeout();
        loop {
            if let PluginInstruction::PluginReply(pid, client, g, event, claim) = instructions
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .unwrap()
                .0
            {
                assert_eq!(
                    (pid, client, g),
                    (id, ClientId::new(1), workers.parent_generation)
                );
                assert_eq!(event, Event::CustomMessage(expected.into(), "body".into()));
                break claim;
            }
        }
    };
    let before = generations(&test);
    let legacy_reply = worker_reply(&test, "reply", "echo");
    let sdk = std::env::var_os("YINZ_TEST_SDK_RUNNER").unwrap();
    yinz_test_support::link_executable(Path::new(&sdk), &root.join("sdk"));
    fs::write(
        &path,
        r#"runner "exec"
command "./sdk" "manifest-sdk"
workers "echo"
permissions "ReadApplicationState"
"#,
    )
    .unwrap();
    test.bridge.reload_plugin_with_id(id).unwrap();
    test.finish_reload(id);
    let after = generations(&test);
    assert_ne!(before.0, after.0);
    assert_ne!(before.1, after.1);
    assert!(legacy_reply.claim().is_none());
    let sdk_reply = worker_reply(&test, "next", "next");
    // Roll back the manifest while a reply to the SDK parent is outstanding.
    fs::write(&path, original).unwrap();
    test.bridge.reload_plugin_with_id(id).unwrap();
    test.finish_reload(id);
    let restored = generations(&test);
    assert_ne!(restored.0, before.0);
    assert_ne!(restored.1, before.1);
    assert_ne!(restored.0, after.0);
    assert_ne!(restored.1, after.1);
    assert!(sdk_reply.claim().is_none());
    assert!(worker_reply(&test, "reply", "echo").claim().is_some());
    let log = history(&path);
    let selected = if force_json {
        "json/1"
    } else {
        "yinz-postcard/1"
    };
    for ((parent, child), codec) in [(before, "json/1"), (after, selected), (restored, "json/1")] {
        for (role, generation) in [("parent", parent), ("worker", child)] {
            let selections = selections.lock().unwrap();
            let revisions = &selections[&generation];
            if codec == "json/1" {
                assert!(revisions.is_empty());
            } else {
                assert_eq!(revisions, &sdk_revisions());
            }
            let record =
                format!("generation={generation} phase=worker_ready role={role} codec={codec} ");
            assert!(log.contains(&record), "missing {record} in {log}");
        }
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
            log.lines().filter(|line| *line == "unload").count(),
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
    let config = test.bridge.select_plugin(&run(&root)).unwrap();
    let context = test.selected_context(1, ClientId::new(1), config, false);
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
    let links = tempdir().unwrap();
    let alias = links.path().join("current");
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    let id = start(&mut test, run(&alias));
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

    let before = status(&mut test, id);
    let crash = before.latest_error.unwrap();
    let (_other, other) = fixture("pane", "pane");
    fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&other, &alias).unwrap();
    let target = Url::from_file_path(other.join("plugin.kdl")).unwrap();
    compiler(&other, "exit 42");
    fs::remove_file(other.join("make")).unwrap();
    for (admitted, reason) in [(false, "./make"), (true, "exit status: 42")] {
        if admitted {
            compiler(&other, "exit 42");
        }
        test.bridge.reload_plugin_with_id(id).unwrap();
        if admitted {
            pump_build(&mut test, true);
        }
        let current = status(&mut test, id);
        assert_eq!(current.state, PluginState::Failed);
        assert_eq!(current.location, before.location);
        assert_eq!(current.runner_version, before.runner_version);
        assert_eq!(current.clients, before.clients);
        assert_eq!(test.instance_id(id, second), healthy);
        let detail = current.latest_error.unwrap();
        assert!(detail.contains(&crash), "{detail}");
        assert!(detail.contains(reason), "{detail}");
        assert!(
            detail.contains(&format!("yinz plugins log '{target}'")),
            "{detail}"
        );
        assert!(detail.len() <= 8192);
    }
    fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&root, &alias).unwrap();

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
fn manifest_build_last_crash_retires_reload_error_before_retargeted_retry() {
    let (_dir, root) = fixture("register-crash", REGISTRATION_GRANTS);
    let links = tempdir().unwrap();
    let alias = links.path().join("current");
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&alias));
    let retarget = |path: &Path| {
        fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(path, &alias).unwrap();
        let target = Url::from_file_path(path.join("plugin.kdl")).unwrap();
        format!("yinz plugins log '{target}'")
    };

    let previous = links.path().canonicalize().unwrap().join("previous");
    fs::create_dir(&previous).unwrap();
    compiler(&previous, "exit 42");
    let obsolete = retarget(&previous);
    test.bridge.reload_plugin_with_id(id).unwrap();
    pump_build(&mut test, true);
    let serving = status(&mut test, id);
    assert_eq!(serving.state, PluginState::Running);
    assert!(serving.latest_error.unwrap().contains(&obsolete));

    update(&mut test, id);
    let (generation, instance, crash) = test
        .receiver::<PluginInstruction>()
        .try_iter()
        .find_map(|(i, _)| match i {
            PluginInstruction::PluginFailed {
                plugin_id,
                generation: Some(g),
                instance_id: Some(instance),
                error,
                failed_to_load: false,
                ..
            } if plugin_id == id => Some((g, instance, error)),
            _ => None,
        })
        .expect("last client's crash");
    test.bridge
        .plugin_failed(
            id,
            None,
            Some(generation),
            Some(instance),
            crash.clone(),
            false,
        )
        .unwrap();
    test.settle(id);
    let stopped = status(&mut test, id);
    assert_eq!(stopped.state, PluginState::Failed);
    assert_eq!(stopped.latest_error, Some(crash));
    assert!(!test.bridge.builds.errors.contains_key(&id));

    let retry = links.path().canonicalize().unwrap().join("retry");
    // The URL fits in status on its own, but adding the log marker would clip it.
    #[cfg(target_os = "linux")]
    let retry = (0..12).fold(retry, |path, _| path.join(" ".repeat(200)));
    fs::create_dir_all(&retry).unwrap();
    compiler(&retry, "exit 37");
    let current = retarget(&retry);
    test.bridge.reload_plugin_with_id(id).unwrap();
    test.finish_failed_reload(id);
    let failed = status(&mut test, id);
    assert_eq!(failed.state, PluginState::Failed);
    let detail = failed.latest_error.unwrap();
    assert!(detail.len() <= 8192);
    assert!(detail.contains("exit status: 37"), "{detail}");
    assert!(detail.contains(&current), "{detail}");
    assert!(!detail.contains(&obsolete));
    assert!(!detail.contains("Instance failure"));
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
                        && matches!(event, crate::plugin_process::client::Observation::Read)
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
build "./make"
"#,
    )
    .unwrap();
    yinz_test_support::write_warm_script(&root.join("make"), "exit 0");
    let mut test = TestBridge::new();
    let error = failed_build(&mut test, &root);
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

/// Tell a `commands` peer which list to register at its next load or configuration event.
fn write_commands(root: &Path, names: &[&str]) {
    let list: Vec<_> = names.iter().map(|name| named(name)).collect();
    fs::write(
        root.join("commands.json"),
        serde_json::to_vec(&list).unwrap(),
    )
    .unwrap();
}

fn named(name: &str) -> yinz_types::plugin_commands::CommandInfo {
    yinz_types::plugin_commands::CommandInfo {
        name: name.into(),
        description: format!("Runs {name}. Payload: {{}}"),
    }
}

fn commands_fixture(mode: &str, body: &str, names: &[&str]) -> (tempfile::TempDir, PathBuf) {
    let (dir, root) = fixture(mode, body);
    write_commands(&root, names);
    (dir, root)
}

fn shared(root: &Path, shared: bool) -> RunPlugin {
    run(root).with_configuration(BTreeMap::from([("shared".into(), shared.to_string())]))
}

/// The answers to the peer's `SetCommands` requests, oldest first.
fn command_outcomes(root: &Path) -> Vec<String> {
    calls(root)
        .lines()
        .filter(|line| line.starts_with("commands "))
        .map(str::to_owned)
        .collect()
}

#[test]
fn named_command_registration_needs_a_live_shared_parent_with_pipe() {
    use yinz_types::plugin_commands::{commands_of, owner};
    // None of these manifests declares a permission.
    for (mode, is_shared, refusal) in [
        ("commands", true, None),
        ("commands", false, Some("require shared true")),
        ("commands-silent", true, Some("lacks capability pipe")),
    ] {
        let (_dir, root) = commands_fixture(mode, "", &["gate.open"]);
        let mut test = TestBridge::new();
        let id = start(&mut test, shared(&root, is_shared));
        let outcomes = command_outcomes(&root);
        assert_eq!(outcomes.len(), 1, "{outcomes:?}");
        if let Some(refusal) = refusal {
            assert!(
                outcomes[0].starts_with("commands refused: ") && outcomes[0].contains(refusal),
                "{outcomes:?}"
            );
            assert_eq!(owner("gate.open"), None);
            assert!(status(&mut test, id).commands.is_empty());
        } else {
            assert_eq!(outcomes, ["commands set"]);
            assert_eq!(owner("gate.open"), Some(id));
            assert_eq!(status(&mut test, id).commands, [named("gate.open")]);
            test.bridge.unload_plugin(id).unwrap();
            test.wait_for_executor(id);
        }
        assert!(commands_of(id).is_empty());
    }
}

#[test]
fn named_command_registration_is_refused_for_a_worker() {
    use yinz_types::plugin_commands::commands_of;
    let (_dir, root) = commands_fixture("commands-workers", TWO, &["parent.open"]);
    let mut test = TestBridge::new();
    let id = start(&mut test, shared(&root, true));
    assert_eq!(command_outcomes(&root), ["commands set"]);
    write_commands(&root, &["worker.open"]);
    let workers = registry(&test);
    let (generation, _, _) = workers.worker_state("first");
    post(&workers, "first", "commands");
    workers.barrier(generation);
    let log = worker_log(&root, generation);
    assert!(
        log.contains("commands refused: Background workers cannot register named commands"),
        "{log}"
    );
    assert_eq!(commands_of(id), [named("parent.open")]);
}

#[test]
fn named_command_registration_is_refused_after_the_instance_is_unavailable() {
    use yinz_types::{data::PluginCommand, plugin_commands::owner};
    let (_dir, root) = commands_fixture("commands", "", &["live.open"]);
    let mut test = TestBridge::new();
    let id = start(&mut test, shared(&root, true));
    let instance = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(ClientId::new(1)))
        .unwrap();
    let mut instance = instance.lock().unwrap();
    let env = instance.env_mut();
    let set = |env: &mut crate::plugin_map::PluginEnv| {
        crate::yinz_exports::run_plugin_command(
            env,
            PluginCommand::SetCommands(vec![named("late.open")]),
        )
        .map(drop)
        .map_err(|error| error.to_string())
    };
    for flag in [env.unavailable.clone(), env.cancel.clone()] {
        flag.store(true, Ordering::Release);
        assert!(set(env).unwrap_err().contains("live plugin instance"));
        flag.store(false, Ordering::Release);
    }
    let generation = env.generation.take();
    assert!(set(env).unwrap_err().contains("live plugin instance"));
    env.generation = generation;
    assert_eq!(owner("late.open"), None);
    assert_eq!(owner("live.open"), Some(id));
}

#[test]
fn named_command_collision_names_the_owner_and_keeps_the_previous_list() {
    use yinz_types::plugin_commands::{commands_of, owner};
    let (_first, taken) = commands_fixture("commands", "", &["clash.taken"]);
    let (_second, root) = commands_fixture("commands", "", &["clash.kept"]);
    let mut test = TestBridge::new();
    let holder = start(&mut test, shared(&taken, true));
    let id = start(&mut test, shared(&root, true));
    write_commands(&root, &["clash.free", "clash.taken"]);
    update(&mut test, id);
    let outcomes = command_outcomes(&root);
    assert_eq!(outcomes.len(), 2, "{outcomes:?}");
    assert!(
        outcomes[1].contains(r#""clash.taken" is already registered"#)
            && outcomes[1].contains(&format!("plugin_{holder}")),
        "{outcomes:?}"
    );
    assert_eq!(status(&mut test, id).commands, [named("clash.kept")]);
    assert_eq!(status(&mut test, holder).commands, [named("clash.taken")]);
    assert_eq!(owner("clash.free"), None);
    // The same instance can replace its list, and an empty one clears it.
    write_commands(&root, &["clash.free"]);
    update(&mut test, id);
    assert_eq!(commands_of(id), [named("clash.free")]);
    write_commands(&root, &[]);
    update(&mut test, id);
    assert_eq!(
        command_outcomes(&root)[2..],
        ["commands set", "commands set"]
    );
    assert!(status(&mut test, id).commands.is_empty());
}

#[test]
fn named_command_reload_lets_the_replacement_register_the_same_names() {
    use yinz_types::plugin_commands::commands_of;
    let (_dir, root) = commands_fixture("commands", "", &["swap.keep", "swap.old"]);
    let mut test = TestBridge::new();
    let id = test.bridge.next_plugin_id();
    let seen = Arc::new(Mutex::new(vec![]));
    let trace = seen.clone();
    let _probe = discovery::observe(&root.join("plugin.kdl"), move |_, _, _, event| {
        if event == discovery::Event::Initialized {
            trace.lock().unwrap().push(commands_of(id).len());
        }
    });
    assert_eq!(start(&mut test, shared(&root, true)), id);
    assert_eq!(commands_of(id).len(), 2);
    write_commands(&root, &["swap.keep", "swap.new"]);
    test.bridge.reload_plugin_with_id(id).unwrap();
    test.finish_reload(id);
    assert_eq!(command_outcomes(&root), ["commands set", "commands set"]);
    assert_eq!(
        status(&mut test, id).commands,
        [named("swap.keep"), named("swap.new")]
    );
    // The old instance had released its names before the replacement was initialized.
    assert_eq!(*seen.lock().unwrap(), [0, 0]);
}

#[test]
fn named_command_unload_and_crash_remove_the_names() {
    use yinz_types::plugin_commands::{commands_of, owner};
    let (_dir, root) = commands_fixture("commands", "", &["end.unload"]);
    let mut test = TestBridge::new();
    let id = start(&mut test, shared(&root, true));
    assert_eq!(status(&mut test, id).commands, [named("end.unload")]);
    test.bridge.unload_plugin(id).unwrap();
    test.wait_for_executor(id);
    assert_eq!(owner("end.unload"), None);

    let (_dir, root) = commands_fixture("commands", "", &["end.crash"]);
    let id = start(&mut test, shared(&root, true));
    assert_eq!(status(&mut test, id).commands, [named("end.crash")]);
    test.pipe(id, "crash");
    test.settle(id);
    let (generation, instance, error) = test
        .receiver::<PluginInstruction>()
        .try_iter()
        .find_map(|(i, _)| match i {
            PluginInstruction::PluginFailed {
                generation,
                instance_id,
                error,
                failed_to_load: false,
                ..
            } => Some((generation, instance_id, error)),
            _ => None,
        })
        .expect("the crash is reported");
    test.bridge
        .plugin_failed(id, None, generation, instance, error, false)
        .unwrap();
    test.wait_for_executor(id);
    // The failed plugin is still listed, without its commands.
    let failed = status(&mut test, id);
    assert_eq!(failed.state, PluginState::Failed);
    assert!(failed.commands.is_empty(), "{failed:?}");
    assert!(commands_of(id).is_empty());
    assert_eq!(owner("end.crash"), None);
}

/// Send `payload` to the command `name` on the CLI pipe `stream`, as a client's call.
fn call_command(test: &mut TestBridge, id: PluginId, stream: &str, name: &str, payload: &str) {
    let message = PipeMessage::new(
        PipeSource::Cli(stream.into()),
        name,
        &Some(payload.into()),
        &None,
        true,
    );
    test.bridge
        .pipe_with_origin(
            vec![(Some(id), None, message)],
            tokio::sync::mpsc::channel(1).0,
            None,
            Some(ClientId::new(1)),
            None,
        )
        .unwrap();
}

/// Let the peer finish its work, pass on what it reported, and return what the callers were told.
fn call_results(test: &mut TestBridge, id: PluginId) -> Vec<(String, Result<(), String>)> {
    test.wait_for_executor(id);
    let results = test.pipe_outcomes();
    test.wait_for_executor(id);
    results
}

/// The IDs of the calls the peer received, oldest first.
fn received_calls(root: &Path) -> Vec<String> {
    calls(root)
        .lines()
        .filter_map(|line| Some(line.strip_prefix("call ")?.split_once(' ')?.0.to_owned()))
        .collect()
}

fn assert_stopped(results: &[(String, Result<(), String>)], stream: &str) {
    let [(name, Err(error))] = results else {
        panic!("{results:?}");
    };
    assert_eq!(name, stream);
    assert!(
        error.starts_with("stopped: ") && error.ends_with("the outcome is unknown"),
        "{error}"
    );
}

/// Handle pipe reports until the instance releases its pipes. Unloading also retires the
/// executor's queue for the plugin, so this waits for the instance's own report instead of an
/// executor barrier.
fn released_pipes(
    test: &mut TestBridge,
    id: PluginId,
    instance: PluginInstanceId,
) -> Vec<(String, Result<(), String>)> {
    let instructions = test.receiver::<PluginInstruction>();
    let mut results = vec![];
    loop {
        match instructions
            .recv_timeout(rv::default_timeout())
            .expect("the instance releases its pipes")
            .0
        {
            PluginInstruction::ReleasePluginInstancePipes(plugin, released) => {
                assert_eq!((plugin, released), (id, instance));
                results.extend(test.bridge.release_plugin_instance_pipes(plugin, released));
                return results;
            },
            PluginInstruction::PipeCompleted(completion) => {
                results.extend(test.bridge.update_cli_pipe_state(vec![completion]));
            },
            _ => {},
        }
    }
}

#[test]
fn named_command_call_stops_when_the_provider_unloads_or_crashes() {
    for crash in [false, true] {
        let (_dir, root) = commands_fixture("commands", "", &["held.open"]);
        let mut test = TestBridge::new();
        let id = start(&mut test, shared(&root, true));
        let instance = test.instance_id(id, ClientId::new(1));
        call_command(&mut test, id, "held", "held.open", "wait");
        assert!(call_results(&mut test, id).is_empty());
        assert_eq!(received_calls(&root).len(), 1);
        if crash {
            // The crash is reported by the message that caused it and fails that pipe as before.
            test.pipe(id, "crash");
            test.wait_for_executor(id);
            test.bridge
                .plugin_failed(id, None, None, Some(instance), "exited".into(), false)
                .unwrap();
        } else {
            test.bridge.unload_plugin(id).unwrap();
        }
        let mut results = released_pipes(&mut test, id, instance);
        results.extend(test.pipe_outcomes());
        results.retain(|(stream, _)| stream != "crash");
        assert_stopped(&results, "held");
        assert!(test.bridge.call_checks.is_empty());
    }
}

fn start_host_command(cwd: Option<PathBuf>) -> (TestBridge, PluginId) {
    use yinz_types::plugin_commands::owner;
    let mut test = TestBridge::new();
    test.bridge.worker_image = Some(
        crate::plugin_authoring::worker::pin_server_executable()
            .unwrap()
            .into_test_companion(),
    );
    let client = ClientId::new(1);
    test.connect(&[client]);
    let run = RunPlugin {
        location: RunPluginLocation::Yinz(PluginTag::new("host-command")),
        ..Default::default()
    }
    .with_configuration(BTreeMap::from([("shared".into(), "true".into())]));
    let (id, _) = test
        .bridge
        .load_plugin(
            &Some(run.clone()),
            None,
            Size { rows: 5, cols: 40 },
            cwd.clone(),
            false,
            Some(client),
            PaneRequest::Parked {
                run: RunPluginOrAlias::RunPlugin(run),
                cwd,
                client_id: client,
            },
        )
        .unwrap();
    test.finish_reload(id);
    assert_eq!(owner("yinz.host"), Some(id));
    (test, id)
}

#[test]
fn postcard_named_command_provider_and_worker_selection() {
    use yinz_plugin_protocol::postcard::CAPABILITY;
    if reexec_with_postcard(false) {
        return;
    }
    for (mode, worker, is_shared, expected) in [
        ("commands", "test", true, "json/1"),
        ("commands", "test", false, CAPABILITY),
        ("manifest-sdk", "echo", true, CAPABILITY),
    ] {
        let dir = tempdir().unwrap();
        let pane = if mode == "commands" { "pane" } else { "" };
        let root = yinz_test_support::stage_sdk_peer(
            dir.path(),
            mode,
            &format!("{pane}\nworkers \"{worker}\"\npermissions \"ReadApplicationState\""),
        );
        let codecs = Watched::new(HashMap::new());
        let observed = codecs.clone();
        let _guard = source::observe(&root.join("plugin.kdl"), move |generation, phase| {
            if let source::Phase::Ready(runtime) = phase {
                observed
                    .lock()
                    .insert(generation, (runtime.codec(), runtime.selected_revisions()));
            }
        });
        let mut test = TestBridge::new();
        start(&mut test, shared(&root, is_shared));
        let workers = registry(&test);
        for generation in [workers.parent_generation, workers.worker_state(worker).0] {
            let (codec, revisions) =
                codecs.wait_until("runner selection", rv::default_timeout(), |seen| {
                    seen.get(&generation).cloned()
                });
            assert_eq!(
                codec, expected,
                "{mode} shared={is_shared} generation={generation}"
            );
            assert_eq!(
                revisions,
                if expected == CAPABILITY {
                    sdk_revisions()
                } else {
                    vec![]
                }
            );
        }
    }
}

#[test]
fn host_command_large_read_default() {
    check_host_command_read(false);
}

#[test]
fn host_command_large_read_forced_json() {
    check_host_command_read(true);
}

fn check_host_command_read(force_json: bool) {
    use yinz_plugin_protocol::{decode_typed_reply, TypedReply};
    use yinz_types::data::CommandType;

    if reexec_with_postcard(force_json) {
        return;
    }
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (mut test, id) = start_host_command(Some(root.clone()));
    for size in [24, 4 << 20] {
        let bytes = vec![0xab; size];
        fs::write(root.join("fixture"), &bytes).unwrap();
        call_command(
            &mut test,
            id,
            "read",
            "yinz.host",
            r#"{"FsRead":{"path":"/host/fixture","max_bytes":null,"offset":null}}"#,
        );
        test.wait_for_executor(id);
        for (instruction, _) in test.receiver::<PluginInstruction>().try_iter() {
            if let PluginInstruction::ReplyToCall {
                plugin_id,
                instance_id,
                call,
                result,
            } = instruction
            {
                let text = result.expect("successful read");
                test.bridge
                    .reply_to_call(plugin_id, instance_id, &call, Ok(text));
            }
        }
        let [(stream, text)] = &outputs(&test)[..] else {
            panic!("expected one CLI reply")
        };
        assert_eq!(stream, "read");
        let value = serde_json::from_str(text).unwrap();
        let TypedReply::FsRead(contents) = decode_typed_reply(&CommandType::FsRead, value).unwrap()
        else {
            panic!("expected file bytes")
        };
        assert!(contents == bytes);
    }
}

/// The real builtin waits for the screen to save the session. The list must answer meanwhile, and
/// a stop must report the call, because the save cannot finish within the unload's grace.
#[test]
fn host_command_in_flight_leaves_the_list_free_and_ends_as_stopped() {
    use yinz_types::plugin_commands::owner;
    let (mut test, id) = start_host_command(None);
    let client = ClientId::new(1);
    let idle = status(&mut test, id);
    let instance = test.instance_id(id, client);
    let screen = test.receiver::<ScreenInstruction>();

    call_command(&mut test, id, "held", "yinz.host", "\"SaveSession\"");
    // The host call is in progress from here until the completion is released.
    let completion = loop {
        let (instruction, _) = screen
            .recv_timeout(rv::default_timeout())
            .expect("the save request reaches the screen");
        if let ScreenInstruction::SaveSession(_, completion) = instruction {
            break completion.expect("the host waits for the save");
        }
    };
    assert_eq!(status(&mut test, id), idle);

    let cancel = test.bridge.cancel_tokens[&id].clone();
    let (armed, _grace) = tokio::sync::oneshot::channel();
    let (start, started) = tokio::sync::oneshot::channel();
    let (expired, cancelled) = tokio::sync::oneshot::channel();
    WATCHDOGS.lock().unwrap().insert(
        Arc::as_ptr(&cancel) as usize,
        WatchdogGate {
            armed,
            start: started,
            expired,
        },
    );
    test.bridge.unload_plugin(id).unwrap();
    start.send(()).unwrap();
    // A save released before the cancellation would return its real reply.
    yinz_bus::global_async_runtime::get_tokio_runtime()
        .block_on(async { tokio::time::timeout(rv::default_timeout(), cancelled).await })
        .expect("the unload cancels the busy plugin")
        .unwrap();
    drop(completion);
    let mut results = released_pipes(&mut test, id, instance);
    results.extend(test.pipe_outcomes());
    assert_stopped(&results, "held");
    test.wait_for_executor(id);
    assert_eq!(owner("yinz.host"), None);
}

#[test]
fn named_command_call_of_an_old_generation_cannot_answer_a_new_one() {
    let (_dir, root) = commands_fixture("commands", "", &["again.open"]);
    let mut test = TestBridge::new();
    let id = start(&mut test, shared(&root, true));
    let old = test.instance_id(id, ClientId::new(1));
    call_command(&mut test, id, "old", "again.open", "wait");
    assert!(call_results(&mut test, id).is_empty());
    test.bridge.reload_plugin_with_id(id).unwrap();
    test.finish_reload(id);
    let mut results = call_results(&mut test, id);
    results.extend(call_results(&mut test, id));
    assert_stopped(&results, "old");

    call_command(&mut test, id, "new", "again.open", "wait");
    assert!(call_results(&mut test, id).is_empty());
    let received = received_calls(&root);
    let [old_call, new_call] = &received[..] else {
        panic!("{received:?}");
    };
    assert_ne!(old_call, new_call);
    // The old instance names the new call, and the new instance names the old one.
    test.bridge
        .reply_to_call(id, old, new_call, Ok("from the old instance".into()));
    let answer =
        |call: &str, text: &str| serde_json::json!({"call":call,"result":{"Ok":text}}).to_string();
    call_command(&mut test, id, "late", "answer", &answer(old_call, "late"));
    assert_eq!(call_results(&mut test, id), [("late".into(), Ok(()))]);
    assert_eq!(outputs(&test), Vec::<(String, String)>::new());

    call_command(&mut test, id, "later", "answer", &answer(new_call, "done"));
    test.wait_for_executor(id);
    // Hand the reply over by itself, to see the text before the caller is released.
    let server = test.receiver::<ServerInstruction>();
    let mut replied = false;
    for (instruction, _) in test.receiver::<PluginInstruction>().try_iter() {
        if let PluginInstruction::ReplyToCall {
            plugin_id,
            instance_id,
            call,
            result,
        } = instruction
        {
            test.bridge
                .reply_to_call(plugin_id, instance_id, &call, result);
            replied = true;
        }
    }
    assert!(replied);
    let sent: Vec<_> = server.try_iter().map(|(i, _)| i).collect();
    assert!(
        matches!(&sent[..], [
            ServerInstruction::CliPipeOutput(stream, text),
            ServerInstruction::UnblockCliPipeInput(released),
        ] if stream == "new" && text == "done" && released == "new"),
        "{sent:?}"
    );
}

/// The texts sent to callers and not read yet.
fn outputs(test: &TestBridge) -> Vec<(String, String)> {
    test.receiver::<ServerInstruction>()
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ServerInstruction::CliPipeOutput(stream, text) => Some((stream, text)),
            _ => None,
        })
        .collect()
}

#[test]
fn named_command_call_cached_while_loading_is_decided_at_replay() {
    let (_dir, root) = commands_fixture("commands", "", &["early.open"]);
    let mut test = TestBridge::new();
    let id = start(&mut test, shared(&root, true));
    test.bridge.reload_plugin_with_id(id).unwrap();
    let answer = r#"{"result":{"Err":"too early"}}"#;
    call_command(&mut test, id, "early", "early.open", answer);
    assert!(received_calls(&root).is_empty());
    test.finish_reload(id);
    assert_eq!(received_calls(&root).len(), 1);
    assert_eq!(
        call_results(&mut test, id),
        [("early".into(), Err("failed: too early".into()))]
    );
}

#[test]
fn named_command_call_survives_checks_of_a_live_provider() {
    let (_dir, root) = commands_fixture("commands", "", &["alive.open"]);
    let mut test = TestBridge::new();
    let id = start(&mut test, shared(&root, true));
    let owner = (id, test.instance_id(id, ClientId::new(1)));
    let instructions = test.receiver::<PluginInstruction>();
    // The next check is due only when the finished one asks for it.
    let next_check = || loop {
        match instructions
            .recv_timeout(rv::default_timeout())
            .expect("another check")
            .0
        {
            PluginInstruction::CheckHeldCall {
                plugin_id,
                instance_id,
            } => {
                assert_eq!((plugin_id, instance_id), owner);
                return;
            },
            PluginInstruction::PluginFailed { error, .. } => panic!("{error}"),
            _ => {},
        }
    };
    call_command(&mut test, id, "held", "alive.open", "wait");
    assert!(call_results(&mut test, id).is_empty());
    for _ in 0..2 {
        assert!(test.bridge.call_checks.contains(&owner));
        next_check();
        test.bridge.check_held_call(owner.0, owner.1);
    }
    assert!(test.bridge.pending_pipes.holds_call(owner.0, owner.1));
    let call = &received_calls(&root)[0];
    let answer = serde_json::json!({"call":call,"result":{"Ok":"done"}}).to_string();
    call_command(&mut test, id, "answer", "answer", &answer);
    let mut results = call_results(&mut test, id);
    results.sort();
    assert_eq!(
        results,
        [("answer".into(), Ok(())), ("held".into(), Ok(()))]
    );
    // `pipe_outcomes` can already have handled the pending check.
    if test.bridge.call_checks.contains(&owner) {
        next_check();
        test.bridge.check_held_call(owner.0, owner.1);
    }
    assert!(test.bridge.call_checks.is_empty());
}

#[test]
fn named_command_call_refuses_an_oversized_reply() {
    use yinz_types::data::PluginCommand;
    let (_dir, root) = commands_fixture("commands", "", &["large.open"]);
    let mut test = TestBridge::new();
    let id = start(&mut test, shared(&root, true));
    let instance = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(ClientId::new(1)))
        .unwrap();
    let mut instance = instance.lock().unwrap();
    let text = "x".repeat(crate::yinz_exports::MAX_CALL_REPLY_BYTES + 1);
    for result in [Ok(text.clone()), Err(text)] {
        let error = crate::yinz_exports::run_plugin_command(
            instance.env_mut(),
            PluginCommand::ReplyToCall {
                call: "1".into(),
                result,
            },
        )
        .map(drop)
        .unwrap_err()
        .to_string();
        assert!(error.contains("byte limit"), "{error}");
    }
    assert!(!test
        .receiver::<PluginInstruction>()
        .try_iter()
        .any(|(i, _)| matches!(i, PluginInstruction::ReplyToCall { .. })));
}

/// Guards terminal 7 from the running instance and returns the generation that owns the guard.
fn set_close_guard(test: &TestBridge, id: PluginId) -> u64 {
    use yinz_types::data::PluginCommand;
    let instance = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(ClientId::new(1)))
        .unwrap();
    crate::yinz_exports::run_plugin_command(
        instance.lock().unwrap().env_mut(),
        PluginCommand::SetPaneCloseGuard {
            pane_id: yinz_types::internal_ids::TerminalId::new(7),
            reason: Some("busy".into()),
        },
    )
    .unwrap();
    test.receiver::<ScreenInstruction>()
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            ScreenInstruction::SetPaneCloseGuard {
                plugin_id,
                generation,
                ..
            } if plugin_id == id => Some(generation),
            _ => None,
        })
        .expect("the guard is sent to the screen")
}

/// The generations of `id` whose guards the screen was asked to drop since the last call.
fn dropped_close_guards(
    screen: &channels::Receiver<(ScreenInstruction, yinz_types::diagnostics::ErrorContext)>,
    id: PluginId,
) -> Vec<u64> {
    screen
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ScreenInstruction::DropPaneCloseGuards {
                plugin_id,
                generation,
            } if plugin_id == id => Some(generation),
            _ => None,
        })
        .collect()
}

const CLOSE_GUARD: &str = "permissions \"ChangeApplicationState\"";

#[test]
fn close_guard_is_dropped_by_reload_before_the_replacement_initializes() {
    let (_dir, root) = commands_fixture("commands", CLOSE_GUARD, &[]);
    let mut test = TestBridge::new();
    let id = start(&mut test, shared(&root, true));
    let old = set_close_guard(&test, id);
    let screen = test.receiver::<ScreenInstruction>();
    let seen = Arc::new(Mutex::new(vec![]));
    let trace = seen.clone();
    let _probe = discovery::observe(&root.join("plugin.kdl"), move |_, _, _, event| {
        if event == discovery::Event::Initialized {
            trace
                .lock()
                .unwrap()
                .push(dropped_close_guards(&screen, id));
        }
    });

    test.bridge.reload_plugin_with_id(id).unwrap();
    test.finish_reload(id);

    assert_eq!(*seen.lock().unwrap(), [[old]]);
    assert_ne!(set_close_guard(&test, id), old);
}

#[test]
fn close_guard_is_dropped_by_unload_and_crash() {
    for crash in [false, true] {
        let (_dir, root) = commands_fixture("commands", CLOSE_GUARD, &[]);
        let mut test = TestBridge::new();
        let id = start(&mut test, shared(&root, true));
        let generation = set_close_guard(&test, id);
        if crash {
            test.pipe(id, "crash");
            test.settle(id);
            let (failed, instance, error) = test
                .receiver::<PluginInstruction>()
                .try_iter()
                .find_map(|(i, _)| match i {
                    PluginInstruction::PluginFailed {
                        generation,
                        instance_id,
                        error,
                        failed_to_load: false,
                        ..
                    } => Some((generation, instance_id, error)),
                    _ => None,
                })
                .expect("the crash is reported");
            test.bridge
                .plugin_failed(id, None, failed, instance, error, false)
                .unwrap();
        } else {
            test.bridge.unload_plugin(id).unwrap();
        }
        test.wait_for_executor(id);

        let screen = test.receiver::<ScreenInstruction>();
        assert_eq!(
            dropped_close_guards(&screen, id),
            [generation],
            "crash: {crash}"
        );
    }
}

/// A plugin that is not running in the test bridge, so its results stay readable.
const ABSENT: (PluginId, u64) = (PluginId::new(777), u64::MAX);

fn plugin_call(test: &mut TestBridge, id: &str, name: &str, payload: &str) {
    test.bridge
        .call_command(
            CommandCaller {
                plugin_id: ABSENT.0,
                generation: ABSENT.1,
                client_id: ClientId::new(1),
                id: id.into(),
            },
            name.into(),
            Some(payload.into()),
            tokio::sync::mpsc::channel(1).0,
        )
        .unwrap();
}

/// Let the peer finish its work and return the results sent to [`ABSENT`].
fn plugin_results(test: &mut TestBridge, id: PluginId) -> Vec<serde_json::Value> {
    for _ in 0..2 {
        assert!(call_results(test, id).is_empty(), "no CLI pipe is waiting");
    }
    std::mem::take(&mut test.command_results)
        .into_iter()
        .map(|(plugin, generation, result)| {
            assert_eq!((plugin, generation), ABSENT);
            result
        })
        .collect()
}

fn assert_result_stopped(results: &[serde_json::Value], id: &str) {
    let [result] = results else {
        panic!("{results:?}");
    };
    assert_eq!(result["id"], id);
    let error = &result["result"]["Err"];
    assert_eq!(error["kind"], "stopped", "{result}");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .ends_with("the outcome is unknown"),
        "{result}"
    );
}

#[test]
fn named_command_plugin_call_stops_once_when_the_provider_goes_away() {
    for (end, payload) in [
        ("crash", r#"{"exit":true}"#),
        ("unload", "wait"),
        ("reload", "wait"),
    ] {
        let (_dir, root) = commands_fixture("commands", "", &["gone.open"]);
        let mut test = TestBridge::new();
        let id = start(&mut test, shared(&root, true));
        let instance = test.instance_id(id, ClientId::new(1));
        plugin_call(&mut test, end, "gone.open", payload);
        test.wait_for_executor(id);
        assert_eq!(received_calls(&root).len(), 1);
        match end {
            "unload" => {
                assert!(plugin_results(&mut test, id).is_empty());
                test.bridge.unload_plugin(id).unwrap();
                assert!(released_pipes(&mut test, id, instance).is_empty());
                assert!(test.pipe_outcomes().is_empty());
                let sent: Vec<_> = std::mem::take(&mut test.command_results)
                    .into_iter()
                    .map(|(_, _, result)| result)
                    .collect();
                assert_result_stopped(&sent, end);
                continue;
            },
            "reload" => {
                assert!(plugin_results(&mut test, id).is_empty());
                test.bridge.reload_plugin_with_id(id).unwrap();
                test.finish_reload(id);
            },
            _ => {},
        }
        assert_result_stopped(&plugin_results(&mut test, id), end);
        assert!(plugin_results(&mut test, id).is_empty());
    }
}

/// The name is looked up when the call arrives and checked again when the loaded provider gets it.
#[test]
fn named_command_plugin_call_cached_while_loading_is_decided_at_replay() {
    for (kept, name) in [(true, "wait.kept"), (false, "wait.dropped")] {
        let (_dir, root) = commands_fixture("commands", "", &[name]);
        let mut test = TestBridge::new();
        let id = start(&mut test, shared(&root, true));
        if !kept {
            write_commands(&root, &["wait.other"]);
        }
        // The old instance keeps its names until the executor disposes of it.
        let release = test.hold_executor(id);
        test.bridge.reload_plugin_with_id(id).unwrap();
        plugin_call(&mut test, "early", name, r#"{"result":{"Ok":"ready"}}"#);
        assert!(test.bridge.pending_pipes.has_recipient(id));
        release.send(()).unwrap();
        test.finish_reload(id);
        let results = plugin_results(&mut test, id);
        let [result] = &results[..] else {
            panic!("{results:?}");
        };
        assert_eq!(result["id"], "early");
        if kept {
            assert_eq!(result["result"]["Ok"], "ready");
        } else {
            assert_eq!(result["result"]["Err"]["kind"], "not_found", "{result}");
        }
        assert_eq!(calls(&root).contains("piped "), kept);
    }
}

/// 32 MiB of quotes is a legal reply, and takes 128 MiB in the caller's frame.
#[test]
fn named_command_plugin_call_reports_a_reply_too_large_for_the_caller() {
    let (_dir, root) = commands_fixture("commands", "", &["huge.open"]);
    let mut test = TestBridge::new();
    let id = start(&mut test, shared(&root, true));
    let instance = test.instance_id(id, ClientId::new(1));
    let running = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(ClientId::new(1)))
        .unwrap();
    let generation = running.lock().unwrap().generation().unwrap();
    test.bridge
        .call_command(
            CommandCaller {
                plugin_id: id,
                generation,
                client_id: ClientId::new(1),
                id: "huge".into(),
            },
            "huge.open".into(),
            None,
            tokio::sync::mpsc::channel(1).0,
        )
        .unwrap();
    assert!(call_results(&mut test, id).is_empty());
    let text = "\"".repeat(crate::yinz_exports::MAX_CALL_REPLY_BYTES);
    test.bridge
        .reply_to_call(id, instance, &received_calls(&root)[0], Ok(text));
    let mut events = vec![];
    for (instruction, _) in test.receiver::<PluginInstruction>().try_iter() {
        if let PluginInstruction::PluginReply(plugin, client, owner, event, reply) = instruction {
            assert_eq!((plugin, owner), (id, generation));
            events.push((client, event, Some(reply)));
        }
    }
    assert_eq!(events.len(), 1);
    test.bridge
        .plugin_replies(id, generation, events, tokio::sync::mpsc::channel(1).0)
        .unwrap();
    test.wait_for_executor(id);
    let log = calls(&root);
    let result = log
        .lines()
        .find_map(|line| line.strip_prefix("result "))
        .expect("the caller gets a result");
    let result: serde_json::Value = serde_json::from_str(result).unwrap();
    assert_eq!(
        result,
        serde_json::json!({
            "id": "huge",
            "result": {"Err": {"kind": "failed", "message": "the reply is too large"}},
        })
    );
    assert!(!running.lock().unwrap().is_unavailable());
}

#[test]
fn named_command_plugin_call_refuses_what_it_cannot_deliver() {
    use yinz_types::data::PluginCommand;
    let (_dir, root) = commands_fixture(
        "commands",
        r#"permissions "MessageAndLaunchOtherPlugins""#,
        &["limit.open"],
    );
    let mut test = TestBridge::new();
    let id = start(&mut test, shared(&root, true));
    let running = test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(ClientId::new(1)))
        .unwrap();
    let mut running = running.lock().unwrap();
    let env = running.env_mut();
    let call = |env: &mut crate::plugin_map::PluginEnv, id: &str, payload: Option<String>| {
        crate::yinz_exports::run_plugin_command(
            env,
            PluginCommand::CallCommand {
                id: id.into(),
                name: "limit.open".into(),
                payload,
            },
        )
        .map(drop)
        .map_err(|error| error.to_string())
    };
    let longest = "x".repeat(crate::yinz_exports::MAX_CALL_ID_BYTES);
    let error = call(env, &format!("{longest}x"), None).unwrap_err();
    assert!(error.contains("byte limit"), "{error}");
    // Every quote takes two bytes in the provider's frame.
    let error = call(env, "a", Some("\"".repeat(48 << 20))).unwrap_err();
    assert!(error.contains("payload is too large"), "{error}");
    for flag in [env.unavailable.clone(), env.cancel.clone()] {
        flag.store(true, Ordering::Release);
        assert!(call(env, "a", None)
            .unwrap_err()
            .contains("live plugin instance"));
        flag.store(false, Ordering::Release);
    }
    let generation = env.generation.take();
    assert!(call(env, "a", None)
        .unwrap_err()
        .contains("live plugin instance"));
    env.generation = generation;
    call(env, &longest, None).unwrap();
    let sent: Vec<_> = test
        .receiver::<PluginInstruction>()
        .try_iter()
        .filter_map(|(i, _)| match i {
            PluginInstruction::CallCommand { caller, .. } => Some(caller),
            _ => None,
        })
        .collect();
    assert_eq!(
        sent,
        [CommandCaller {
            plugin_id: id,
            generation: generation.unwrap(),
            client_id: ClientId::new(1),
            id: longest,
        }]
    );
}

/// What the plugins of a test asked the server to do with their key layers, oldest first.
#[derive(Clone, Debug, PartialEq)]
enum Layer {
    Set(ClientId, u64),
    Removed(u64),
}

/// Answers every key layer request, as the server does, and keeps a log of them.
fn serve_layers(test: &TestBridge) -> Watched<Vec<Layer>> {
    let server = test.receiver::<ServerInstruction>();
    let log = Watched::new(vec![]);
    let seen = log.clone();
    std::thread::spawn(move || {
        while let Ok((instruction, _)) = server.recv() {
            let ServerInstruction::SetInputLayer {
                generation,
                client_id,
                layer,
                reply,
            } = instruction
            else {
                continue;
            };
            seen.lock().push(match (client_id, layer) {
                (Some(client), Some(_)) => Layer::Set(client, generation),
                (None, None) => Layer::Removed(generation),
                other => panic!("unexpected key layer request {other:?}"),
            });
            if let Some(reply) = reply {
                reply.send(Ok(())).unwrap();
            }
        }
    });
    log
}

fn wait_for_layers(log: &Watched<Vec<Layer>>, count: usize) -> Vec<Layer> {
    log.wait_until("key layer requests", rv::default_timeout(), |log| {
        (log.len() >= count).then(|| log.clone())
    })
}

const LAYER_GRANTS: &str = r#"permissions "InterceptInput" "RunActionsAsUser""#;
const FIRST: ClientId = ClientId::new(1);

fn set_generation(entry: &Layer) -> u64 {
    match entry {
        Layer::Set(_, generation) => *generation,
        Layer::Removed(_) => panic!("expected a new layer, got {entry:?}"),
    }
}

#[test]
fn input_layer_is_removed_by_reload_before_the_replacement_sets_its_own() {
    let (_dir, root) = fixture("layer", LAYER_GRANTS);
    let mut test = TestBridge::new();
    let log = serve_layers(&test);
    let id = start(&mut test, shared(&root, true));
    let old = set_generation(&wait_for_layers(&log, 1)[0]);

    test.bridge.reload_plugin_with_id(id).unwrap();
    test.finish_reload(id);

    let seen = wait_for_layers(&log, 3);
    let new = set_generation(&seen[2]);
    assert_ne!(new, old);
    assert_eq!(
        seen,
        [
            Layer::Set(FIRST, old),
            Layer::Removed(old),
            Layer::Set(FIRST, new)
        ]
    );
}

#[test]
fn input_layer_set_by_a_failed_load_is_removed() {
    let (_dir, root) = fixture("layer-load-crash", LAYER_GRANTS);
    let mut test = TestBridge::new();
    let log = serve_layers(&test);
    let config = test.bridge.select_plugin(&run(&root)).unwrap();
    let context = test.selected_context(1, FIRST, config, false);
    assert!(test.load(context).is_err());

    let seen = wait_for_layers(&log, 2);
    let generation = set_generation(&seen[0]);
    assert_eq!(
        seen,
        [Layer::Set(FIRST, generation), Layer::Removed(generation)]
    );
}

#[test]
fn input_layer_is_removed_by_unload() {
    let (_dir, root) = fixture("layer", LAYER_GRANTS);
    let mut test = TestBridge::new();
    let log = serve_layers(&test);
    let id = start(&mut test, shared(&root, true));
    test.bridge.unload_plugin(id).unwrap();

    let seen = wait_for_layers(&log, 2);
    let generation = set_generation(&seen[0]);
    assert_eq!(
        seen,
        [Layer::Set(FIRST, generation), Layer::Removed(generation)]
    );
}

#[test]
fn input_layer_of_one_crashed_client_leaves_the_others() {
    let (_dir, root) = fixture("layer-crash", LAYER_GRANTS);
    let mut test = TestBridge::new();
    let log = serve_layers(&test);
    let id = start(&mut test, run(&root));
    let second = ClientId::new(2);
    test.bridge.add_client(second).unwrap();
    test.finish_reload(id);
    let before = wait_for_layers(&log, 2);
    let (crashed, healthy) = (set_generation(&before[0]), set_generation(&before[1]));
    assert_eq!(
        before,
        [Layer::Set(FIRST, crashed), Layer::Set(second, healthy)]
    );

    update(&mut test, id);
    let (failed, instance, error) = test
        .receiver::<PluginInstruction>()
        .try_iter()
        .find_map(|(i, _)| match i {
            PluginInstruction::PluginFailed {
                generation,
                instance_id,
                error,
                failed_to_load: false,
                ..
            } => Some((generation, instance_id, error)),
            _ => None,
        })
        .expect("the crash is reported");
    assert_eq!(failed, Some(crashed));
    test.bridge
        .plugin_failed(id, None, failed, instance, error, false)
        .unwrap();
    test.wait_for_executor(id);
    assert_eq!(wait_for_layers(&log, 3)[2..], [Layer::Removed(crashed)]);

    // The healthy instance keeps its layer until it goes too.
    test.bridge.unload_plugin(id).unwrap();
    assert_eq!(
        wait_for_layers(&log, 4)[2..],
        [Layer::Removed(crashed), Layer::Removed(healthy)]
    );
}

/// Handles layer reports and process checks as the plugin thread does, until `done`.
fn run_layer_checks(
    test: &mut TestBridge,
    id: PluginId,
    mut done: impl FnMut(&TestBridge, Option<&PluginInstruction>) -> bool,
) {
    let instructions = test.receiver::<PluginInstruction>();
    while !done(test, None) {
        let (instruction, _) = instructions
            .recv_timeout(rv::default_timeout())
            .expect("another layer report or check");
        let finished = done(test, Some(&instruction));
        match instruction {
            PluginInstruction::InputLayerHeld {
                plugin_id,
                instance_id,
                client_id,
                held,
            } => test
                .bridge
                .input_layer_held(plugin_id, instance_id, client_id, held),
            PluginInstruction::CheckHeldCall {
                plugin_id,
                instance_id,
            } => test.bridge.check_held_call(plugin_id, instance_id),
            PluginInstruction::PluginFailed {
                generation,
                instance_id,
                error,
                failed_to_load: false,
                ..
            } => test
                .bridge
                .plugin_failed(id, None, generation, instance_id, error, false)
                .unwrap(),
            _ => {},
        }
        if finished {
            return;
        }
    }
}

/// Starts a plugin that sets a layer while it loads, and gives the bridge the report of it, which
/// loading leaves unhandled here.
fn start_with_layer(test: &mut TestBridge, root: &Path) -> (PluginId, PluginInstanceId) {
    let id = start(test, shared(root, true));
    let instance = test.instance_id(id, FIRST);
    test.bridge.input_layer_held(id, instance, FIRST, true);
    (id, instance)
}

#[test]
fn input_layer_is_removed_when_its_idle_plugin_dies() {
    let (_dir, root) = fixture("layer", LAYER_GRANTS);
    let mut test = TestBridge::new();
    let log = serve_layers(&test);
    let (id, instance) = start_with_layer(&mut test, &root);
    let generation = set_generation(&wait_for_layers(&log, 1)[0]);
    // A live plugin passes its checks and keeps the layer.
    let mut checks = 0;
    run_layer_checks(&mut test, id, |_, instruction| {
        assert!(!matches!(
            instruction,
            Some(PluginInstruction::PluginFailed { .. })
        ));
        checks += usize::from(matches!(
            instruction,
            Some(PluginInstruction::CheckHeldCall { .. })
        ));
        checks == 2
    });
    assert_eq!(log.lock().len(), 1);

    let pid = calls(&root)
        .lines()
        .find_map(|line| line.strip_prefix("pid ")?.parse().ok())
        .unwrap();
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();

    // Nothing calls the plugin again.
    run_layer_checks(&mut test, id, |_, instruction| {
        matches!(instruction, Some(PluginInstruction::PluginFailed { .. }))
    });
    test.wait_for_executor(id);
    assert_eq!(wait_for_layers(&log, 2)[1..], [Layer::Removed(generation)]);
    assert_eq!(status(&mut test, id).state, PluginState::Failed);
    test.bridge.release_plugin_instance_pipes(id, instance);
    assert!(test.bridge.layer_holders.is_empty() && test.bridge.call_checks.is_empty());
}

#[test]
fn input_layer_checks_stop_when_no_client_has_a_layer() {
    let (_dir, root) = fixture("layer", LAYER_GRANTS);
    let mut test = TestBridge::new();
    let _log = serve_layers(&test);
    let (id, instance) = start_with_layer(&mut test, &root);
    let owner = (id, instance);
    let second = ClientId::new(2);
    test.bridge.add_client(second).unwrap();
    test.bridge.input_layer_held(id, instance, second, true);
    // One client's layer goes, and the other's still needs the checks.
    test.bridge.input_layer_held(id, instance, FIRST, false);
    assert!(test.bridge.layer_holders.contains_key(&owner));
    test.bridge.remove_client(second);
    assert!(test.bridge.layer_holders.is_empty());
    // The check under way finds nothing to check, and asks for no other.
    run_layer_checks(&mut test, id, |test, _| test.bridge.call_checks.is_empty());
}

const TWO: &str = "workers \"first\" \"second\"";

fn registry(test: &TestBridge) -> Arc<Workers> {
    let mut all = test.bridge.plugin_map.lock().unwrap().all_workers();
    assert_eq!(all.len(), 1);
    all.pop().unwrap()
}

fn worker_log(root: &Path, generation: u64) -> String {
    fs::read_to_string(root.join(format!("worker-{generation}"))).unwrap()
}

fn post(workers: &Workers, name: &str, job: &str) {
    workers
        .post(name, ClientId::new(1), job.into(), "body".into())
        .unwrap();
}

fn control(root: &Path) -> UnixDatagram {
    let socket = UnixDatagram::bind(root.join("control")).unwrap();
    socket
        .set_read_timeout(Some(rv::default_timeout()))
        .unwrap();
    socket
}

fn receive(socket: &UnixDatagram) -> String {
    let mut bytes = [0; 64];
    let len = socket.recv(&mut bytes).unwrap();
    String::from_utf8(bytes[..len].into()).unwrap()
}

fn failure(test: &TestBridge, id: PluginId, name: &str) -> String {
    let screen = test.receiver::<ScreenInstruction>();
    let end = Instant::now() + rv::default_timeout();
    loop {
        if let ScreenInstruction::PluginNotify {
            plugin_id, text, ..
        } = screen
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap()
            .0
        {
            assert_eq!(plugin_id, id);
            assert!(
                text.contains(name) && text.contains(&format!("yinz plugins log plugin_{id}")),
                "{text}"
            );
            return text;
        }
    }
}

#[test]
fn manifest_worker_discovery_and_launch_order() {
    for mode in [
        "workers",
        "names-workers",
        "describe-names-workers",
        "describe-workers",
    ] {
        let pane = if mode.starts_with("describe") {
            "pane"
        } else {
            ""
        };
        let (_dir, root) = fixture(mode, &format!("{pane}\n{TWO}"));
        fs::write(root.join("names.json"), r#"["second","first"]"#).unwrap();
        let trace = prep::Trace::default();
        let _guard = prep::observe(&root.join("plugin.kdl"), trace.clone());
        let mut test = TestBridge::new();
        let id = start(&mut test, run(&root));
        let workers = registry(&test);
        let log = calls(&root);
        assert_eq!(
            log.matches("names").count(),
            usize::from(mode.contains("names"))
        );
        assert_eq!(
            log.matches("describe").count(),
            usize::from(mode.contains("describe"))
        );
        let mut pids = HashSet::new();
        let mut generations = HashSet::from([workers.parent_generation]);
        let mut order = vec![];
        for name in ["first", "second"] {
            let (g, _, _) = workers.worker_state(name);
            order.push((g, name.to_owned()));
            workers.barrier(g);
            let log = worker_log(&root, g);
            assert!(
                log.contains(&format!("init one argument {id} {g}")),
                "{log}"
            );
            assert!(generations.insert(g));
            assert!(pids.insert(
                log.lines()
                    .next()
                    .unwrap()
                    .strip_prefix(&format!("worker {name} "))
                    .unwrap()
                    .to_owned()
            ));
        }
        assert_eq!(
            trace
                .lock()
                .iter()
                .filter_map(|event| match event {
                    prep::Event::Spawn(_, g, name, ..) => Some((*g, name.clone())),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            order
        );
    }
    let (_dir, root) = fixture("names", "");
    let mut test = TestBridge::new();
    start(&mut test, run(&root));
    assert_eq!(calls(&root).matches("names").count(), 1);
}

#[test]
fn manifest_worker_invalid_rosters_prevent_spawn() {
    use serde_json::json;
    let logs = description::capture();
    for (mode, declaration, names, reason) in [
        ("pane", TWO, json!([]), "lacks capability workers"),
        ("describe-names-workers", TWO, json!([]), "pane declaration"),
        ("names-workers", "", json!(["first"]), "disagrees"),
        ("names-workers", TWO, json!(["first"]), "disagrees"),
        (
            "names-workers",
            TWO,
            json!(["first", "second", "extra"]),
            "disagrees",
        ),
        (
            "names-workers",
            TWO,
            json!(["first", "Second"]),
            "disagrees",
        ),
        ("names-workers", TWO, json!(["first", "first"]), "duplicate"),
        ("names-workers", TWO, json!([1]), "string"),
        ("names-workers", TWO, json!({}), "array"),
        ("names-workers", TWO, json!([""]), "UTF-8"),
        ("names-workers", TWO, json!(["é".repeat(65)]), "UTF-8"),
        ("names-workers", TWO, json!(["é".repeat(64)]), "disagrees"),
        ("names-workers", TWO, json!(vec!["name"; 17]), "16 worker"),
    ] {
        let (_dir, root) = fixture(mode, declaration);
        fs::write(root.join("names.json"), names.to_string()).unwrap();
        let mut test = TestBridge::new();
        let config = test.bridge.select_plugin(&run(&root)).unwrap();
        let context = test.selected_context(1, ClientId::new(1), config, false);
        let trace = prep::Trace::default();
        let _guard = prep::observe(&root.join("plugin.kdl"), trace.clone());
        let err = format!("{:#}", test.load(context).unwrap_err());
        assert!(
            err.contains(reason) && err.contains("exec") && err.contains("plugin"),
            "{err}"
        );
        assert!(!trace
            .lock()
            .iter()
            .any(|e| matches!(e, prep::Event::Spawn(..))));
        assert!(!calls(&root).contains("load"));
        if reason == "duplicate" {
            let lines = logs.lock().unwrap();
            for marker in ["roster display", "roster diagnostic"] {
                assert!(lines.iter().any(|line| line.contains(root.to_str().unwrap())
                    && line.ends_with(marker)), "{lines:?}");
            }
        }
        if mode.starts_with("describe") {
            assert!(!calls(&root).contains("names"));
        }
    }
}

#[test]
fn manifest_worker_child_ready_admission() {
    for action in *b"rxcy" {
        let (_dir, root) = fixture("workers-ready", TWO);
        let socket = control(&root);
        let mut test = TestBridge::new();
        let config = test.bridge.select_plugin(&run(&root)).unwrap();
        let context = test.selected_context(1, ClientId::new(1), config, false);
        let cancel = context.cancel.clone();
        let trace = prep::Trace::default();
        let _guard = prep::observe(&root.join("plugin.kdl"), trace.clone());
        let (done, result) = mpsc::channel();
        test.bridge.plugin_executor.execute_for_plugin(
            context.plugin_id,
            move |senders, map, clients| {
                let result = PluginLoader::new(context, senders, map, clients)
                    .without_connected_clients()
                    .start_plugin();
                done.send(result).unwrap();
            },
        );
        assert_eq!(receive(&socket), "child");
        trace.wait_until(
            "sibling bound before gated Ready",
            rv::default_timeout(),
            |trace| {
                trace
                    .iter()
                    .any(|e| matches!(e, prep::Event::Bound(..)))
                    .then_some(())
            },
        );
        assert!(!calls(&root).contains("load"));
        if action == b'c' {
            cancel.store(true, Ordering::Release);
        } else {
            socket.send_to(&[action], root.join("child")).unwrap();
        }
        let result = result.recv_timeout(rv::default_timeout()).unwrap();
        if action == b'y' {
            result.unwrap();
            assert!(calls(&root).contains("load"));
        } else {
            let error = format!("{:#}", result.unwrap_err());
            if action == b'r' {
                assert!(
                    error.contains("plugin")
                        && error.contains("script")
                        && error.contains("lacks capability workers"),
                    "{error}"
                );
            }
            assert!(!calls(&root).contains("load"));
            let report = test.owner().wait(|r| {
                r.events
                    .iter()
                    .filter(|e| matches!(e, rv::Event::Joined(..)))
                    .count()
                    >= 2
            });
            for name in ["first", "second"] {
                assert_eq!(
                    report.joined(report.id(&format!("worker:{name}"))),
                    Some(true)
                );
            }
            assert_eq!(
                trace
                    .lock()
                    .iter()
                    .filter(|e| matches!(
                        e,
                        prep::Event::Consume(_, yinz_plugin_protocol::v1::Role::Worker(_), ..)
                    ))
                    .count(),
                1
            );
        }
    }
}

#[test]
fn manifest_worker_initial_busy_fifo_and_rejection() {
    let logs = description::capture();
    let (_dir, root) = fixture("workers-busy", TWO);
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    let workers = registry(&test);
    let (first, bytes, _) = workers.worker_state("first");
    let (second, _, _) = workers.worker_state("second");
    for name in ["hold", "reject", "next"] {
        post(&workers, "first", name);
    }
    post(&workers, "second", "other");
    workers.barrier(second);
    workers.barrier(first);
    assert!(!worker_log(&root, first).contains("job"));
    let charged = bytes.load(Ordering::Relaxed);
    assert_eq!(charged, 3 * POST_OVERHEAD + 26);
    let tick = |generation| {
        test.bridge
            .plugin_tick(id, generation, tokio::sync::mpsc::channel(1).0);
        test.settle(id);
        workers.barrier(generation);
    };
    tick(first);
    assert_eq!(charged, bytes.load(Ordering::Relaxed));
    assert!(worker_log(&root, first).ends_with("job 1 hold body 1\n"));
    assert!(!worker_log(&root, second).contains("tick"));
    tick(first);
    assert_eq!(0, bytes.load(Ordering::Relaxed));
    assert!(worker_log(&root, first).ends_with("job 2 reject body 1\njob 3 next body 1\n"));
    assert!(logs
        .lock()
        .unwrap()
        .iter()
        .any(|line| line.contains("rejected fixture job")));
    tick(second);
    assert!(worker_log(&root, second).ends_with("job 1 other body 1\n"));
    assert!(!test
        .receiver::<ScreenInstruction>()
        .try_iter()
        .any(|(i, _)| matches!(i, ScreenInstruction::PluginNotify { .. })));
}

#[test]
fn manifest_worker_fixed_grant_completion_order() {
    let (_dir, root) = fixture("workers-overlap", r#"workers "first""#);
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    let workers = registry(&test);
    let (first, _, _) = workers.worker_state("first");
    // Queue "read" behind the active parent. Once the parent dispatcher
    // finishes "read", make the worker submit "empty" before "read" reaches
    // its inbox. Each barrier waits for the submitting job to return.
    workers.permissions.lock().unwrap().fixed_dispatch = Some(|workers, request, finished| {
        let job = match (request.id.as_str(), finished) {
            ("parent", false) => "read",
            ("read", true) => "empty",
            _ => return,
        };
        post(workers, "first", job);
        workers.barrier(workers.worker_state("first").0);
    });
    update(&mut test, id);
    workers.barrier(first);
    let log = worker_log(&root, first);
    assert_eq!(
        log.lines()
            .filter(|line| line.starts_with("answer "))
            .collect::<Vec<_>>(),
        ["answer read Denied 1", "answer empty Granted 1"],
        "{log}"
    );
}

#[test]
fn manifest_worker_messages_permissions_and_timer() {
    for granted in [false, true] {
        let grants = if granted {
            "permissions \"ReadApplicationState\""
        } else {
            ""
        };
        let (_dir, root) = fixture("workers-jobs", &format!("{TWO}\n{grants}"));
        let mut test = TestBridge::new();
        let cache = test.bridge.permission_cache_path(None).unwrap();
        let before = fs::read(&cache).ok();
        let id = start(&mut test, run(&root));
        let workers = registry(&test);
        let (first, _, _) = workers.worker_state("first");
        let (second, _, _) = workers.worker_state("second");
        let instructions = test.receiver::<PluginInstruction>();
        update(&mut test, id);
        let next_reply = || {
            let deadline = Instant::now() + rv::default_timeout();
            loop {
                if let PluginInstruction::PluginReply(pid, client, g, event, reply) = instructions
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap()
                    .0
                {
                    assert_eq!(pid, id);
                    return (client, g, event, reply);
                }
            }
        };
        let (client, g, event, reply) = next_reply();
        assert_eq!(client, ClientId::new(1));
        assert_eq!(g, workers.parent_generation);
        assert_eq!(event, Event::CustomMessage("first".into(), "echo".into()));
        test.bridge
            .plugin_replies(
                id,
                g,
                vec![(client, event, Some(reply))],
                tokio::sync::mpsc::channel(1).0,
            )
            .unwrap();
        test.settle(id);
        assert!(reply.claim().is_none());
        assert!(calls(&root).contains("CustomMessage"));
        let actor = ClientId::new(2);
        test.connect(&[client, actor]);
        workers
            .post("first", actor, "permissions".into(), "check".into())
            .unwrap();
        // The first barrier follows the job, the second follows its two private answers.
        workers.barrier(first);
        workers.barrier(first);
        let PluginInstruction::PluginReply(_, _, _, input, claim) =
            crate::test_env::notification(first, actor, Event::InputReceived)
        else {
            panic!()
        };
        workers.send(first, Message::Event(actor, input, Some(claim)));
        workers.barrier(first);
        assert!(claim.claim().is_none());
        if granted {
            workers
                .post("first", actor, "clients".into(), String::new())
                .unwrap();
            workers.barrier(first);
            let screen = test.receiver::<ScreenInstruction>();
            let (pid, client, generation) = screen
                .try_iter()
                .find_map(|(instruction, _)| match instruction {
                    ScreenInstruction::ListClientsToPlugin(pid, client, generation) => {
                        Some((pid, client, generation))
                    },
                    ScreenInstruction::RequestPluginPermissions(..) => {
                        panic!("fixed grants prompted")
                    },
                    _ => None,
                })
                .unwrap();
            assert_eq!((pid, client, generation), (id, actor, Some(first)));
            // Complete the screen request through the same mailbox as the plugin thread.
            test.bridge
                .senders
                .send_plugin_event(pid, client, generation, Event::ListClients(vec![]))
                .unwrap();
            let (target, g, event, reply) = next_reply();
            assert_eq!((target, g), (actor, first));
            test.bridge
                .plugin_replies(
                    id,
                    g,
                    vec![(actor, event, Some(reply))],
                    tokio::sync::mpsc::channel(1).0,
                )
                .unwrap();
            test.settle(id);
            workers.barrier(first);
            assert!(reply.claim().is_none());
            assert!(worker_log(&root, first).contains("ListClients"));
            assert!(!calls(&root).contains("ListClients"));
        }
        workers
            .post("first", actor, "timer".into(), "tick".into())
            .unwrap();
        let (target, g, event, reply) = next_reply();
        assert_eq!((target, g), (actor, first));
        assert!(matches!(event, Event::Timer(_)));
        test.bridge
            .plugin_replies(
                id,
                g,
                vec![(actor, event, Some(reply))],
                tokio::sync::mpsc::channel(1).0,
            )
            .unwrap();
        test.settle(id);
        workers.barrier(first);
        workers.barrier(second);
        assert!(reply.claim().is_none());
        let log = worker_log(&root, first);
        let answer = if granted { "Granted" } else { "Denied" };
        assert!(
            log.contains("job 1 reply echo 1") && log.contains("job 2 permissions check 2"),
            "{log}"
        );
        let expected = if granted {
            "read granted"
        } else {
            r#"read denied 'GetLayoutDir' requires 'ReadApplicationState'; add "ReadApplicationState" to permissions in plugin.kdl and reload the plugin"#
        };
        assert!(log.lines().any(|line| line == expected), "{log}");
        assert_eq!(
            log.matches(&format!("answer read {answer} 2\nanswer empty Granted 2"))
                .count(),
            1,
            "{log}"
        );
        assert_eq!(log.matches("answer ").count(), 2);
        assert_eq!(
            calls(&root)
                .matches(&format!("answer parent {answer} 1"))
                .count(),
            1
        );
        assert_eq!(log.contains("InputReceived"), granted);
        assert!(log.contains("Timer") && log.ends_with(" 2\n"), "{log}");
        assert!(!worker_log(&root, second).contains("event") && !calls(&root).contains("Timer"));
        assert_eq!(fs::read(cache).ok(), before);
        assert!(test.bridge.permission_requests.is_empty());
        assert!(!test
            .receiver::<ScreenInstruction>()
            .try_iter()
            .any(|(i, _)| matches!(i, ScreenInstruction::RequestPluginPermissions(..))));
    }
}

#[test]
fn manifest_worker_failure_shows_log_command_before_long_name() {
    use yinz_panes::ui::notification::{notification_lines, notification_width};

    let logs = description::capture();
    let name = "x".repeat(128);
    let (_dir, root) = fixture("workers", &format!("workers \"{name}\""));
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    post(&registry(&test), &name, "crash");
    let text = failure(&test, id, &name);
    for cols in [30, 40] {
        let width = notification_width(&text, cols).unwrap();
        let visible = notification_lines(&text, width).join(" ");
        assert!(
            visible.starts_with(&format!("Worker failed. yinz plugins log plugin_{id}")),
            "{visible}"
        );
    }
    assert!(logs.lock().unwrap().iter().any(|line| {
        line.contains(root.to_str().unwrap())
            && line.contains(&format!("[exec:{}]", root.join("plugin.kdl").display()))
            && line.contains(&format!("Plugin worker {name} failed"))
    }));
    update(&mut test, id);
    assert!(calls(&root).contains("ConfigWasWrittenToDisk"));
}

#[test]
fn manifest_worker_stop_releases_intercept_registered_during_unload() {
    check_worker_stop(false);
}

#[test]
fn manifest_worker_stop_cancels_queued_git_reload_and_releases_intercept() {
    check_worker_stop(true);
}

fn check_worker_stop(reload_git: bool) {
    let (_dir, root) = fixture(
        if reload_git {
            "workers-stop-git"
        } else {
            "workers-stop"
        },
        &format!("workers \"first\"\n{REGISTRATION_GRANTS}"),
    );
    let socket = control(&root);
    let mut test = TestBridge::new();
    let plugin = if reload_git {
        RunPlugin {
            location: RunPluginLocation::Git(yinz_types::input::git_plugin::GitPlugin {
                repo: root.to_str().unwrap().into(),
                entrypoint: "plugin.kdl".into(),
                revision: None,
            }),
            ..Default::default()
        }
    } else {
        run(&root)
    };
    let id = start(
        &mut test,
        plugin.with_configuration(BTreeMap::from([("shared".into(), "true".into())])),
    );
    let actor = ClientId::new(2);
    test.bridge.add_client(actor).unwrap();
    let workers = registry(&test);
    let (generation, _, _) = workers.worker_state("first");
    let screen = test.receiver::<ScreenInstruction>();
    let server = test.receiver::<ServerInstruction>();
    workers
        .post("first", actor, "register".into(), String::new())
        .unwrap();
    assert_eq!(receive(&socket), "active");
    if reload_git {
        // Git preparation runs separately. Hold the executor until the reload
        // is queued and stop has invalidated its replacement token.
        let (release, hold) = mpsc::channel();
        let (queued, ready) = mpsc::channel();
        let executor = &test.bridge.plugin_executor;
        executor.execute_for_plugin(id, move |_, _, _| {
            hold.recv_timeout(rv::default_timeout()).unwrap();
        });
        executor.before_load(id, move || queued.send(()).unwrap());
        test.bridge.reload_plugin_with_id(id).unwrap();
        // The plugin loop dispatches the replacement after Git selection,
        // even when the manifest has no build command.
        pump_build(&mut test, false);
        ready.recv_timeout(rv::default_timeout()).unwrap();
        let replacement = test.bridge.cancel_tokens[&id].clone();
        test.bridge.unload_plugin(id).unwrap();
        assert!(replacement.load(Ordering::Acquire));
        release.send(()).unwrap();
    } else {
        test.bridge.unload_plugin(id).unwrap();
    }
    assert_eq!(receive(&socket), "closing");
    socket.send_to(b"y", root.join("active")).unwrap();
    let deadline = Instant::now() + rv::default_timeout();
    let mut intercepted = false;
    loop {
        match screen
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
            .0
        {
            ScreenInstruction::InterceptKeyPresses(plugin, client) => {
                assert_eq!((plugin, client), (id, actor));
                intercepted = true;
            },
            ScreenInstruction::SetPluginRegexHighlights {
                plugin_id,
                highlights,
                ..
            } => {
                assert_eq!(plugin_id, id);
                assert_eq!(highlights[0].pattern, "late");
                assert!(intercepted);
                break;
            },
            _ => {},
        }
    }
    socket.send_to(b"y", root.join("closing")).unwrap();
    test.owner()
        .wait(|report| report.has("plugin unregistered"));
    assert_eq!(*workers.joined.lock(), [generation]);
    let releases: Vec<_> = screen
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ScreenInstruction::ClearKeyPressesIntercepts(plugin, client) => {
                assert_eq!((plugin, client), (id, None));
                Some("release")
            },
            ScreenInstruction::ClearAllPluginHighlights(plugin) => {
                assert_eq!(plugin, id);
                Some("clear")
            },
            _ => None,
        })
        .collect();
    assert_eq!(releases, ["release", "clear"]);
    let bindings: Vec<_> = server
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ServerInstruction::RebindKeys {
                plugin_id,
                keys_to_rebind,
                ..
            } if !keys_to_rebind.is_empty() => {
                assert_eq!(plugin_id, Some(id));
                Some("bind")
            },
            ServerInstruction::ResetManifestKeybinds(plugin) => {
                assert_eq!(plugin, id);
                Some("reset")
            },
            _ => None,
        })
        .collect();
    assert_eq!(bindings, ["bind", "reset"]);
    assert_eq!(
        calls(&root)
            .lines()
            .filter(|line| line.starts_with("load "))
            .count(),
        1
    );
}

#[test]
fn manifest_worker_shutdown_interrupt_during_parent_cleanup() {
    check_worker_shutdown(false);
}

#[test]
fn manifest_worker_shutdown_before_callback_during_parent_cleanup() {
    check_worker_shutdown(true);
}

fn check_worker_shutdown(before_entry: bool) {
    use crate::background_worker::tests::{Observations, Step};
    use discovery::Event::{CleanupAttempt, Disposed, Interrupted};

    let logs = description::capture();
    let (_dir, root) = fixture("workers", r#"workers "first""#);
    let socket = control(&root);
    let mut test = TestBridge::new();
    let (interrupted, interrupt) = mpsc::channel();
    let (closing, cleanup) = crossbeam::channel::bounded(1);
    let (release, hold) = crossbeam::channel::bounded(1);
    let timeout = rv::default_timeout();
    let target = Arc::new(OnceLock::new());
    let worker = target.clone();
    let _guard = discovery::observe(&root.join("plugin.kdl"), move |_, g, _, event| {
        match event {
            Interrupted => interrupted.send(g).unwrap(),
            // Hold reporting until BeforeClose clears shared cancellation.
            // Keep the parent short of Workers::stop until the worker departs.
            Disposed if worker.get() == Some(&g) => {
                if before_entry {
                    interrupted.send(g).unwrap();
                }
                cleanup.recv_timeout(timeout).unwrap();
            },
            CleanupAttempt("BeforeClose") => {
                closing.send(()).unwrap();
                hold.recv_timeout(timeout).unwrap();
            },
            _ => {},
        }
    });
    let id = start(&mut test, run(&root));
    let cancel = test.bridge.cancel_tokens[&id].clone();
    let workers = registry(&test);
    let (g, bytes, stopped) = workers.worker_state("first");
    target.set(g).unwrap();
    workers.barrier(g);
    if before_entry {
        let observations = Observations::new(&root.join("plugin.kdl"));
        post(&workers, "first", "queued");
        let enter = observations.next(Step::Job("queued".into())).unwrap();
        test.bridge.cancel_all_plugins();
        enter.send(()).unwrap();
    } else {
        post(&workers, "first", "interrupt");
        assert_eq!(receive(&socket), "active");
        test.bridge.cancel_all_plugins();
    }
    assert_eq!(interrupt.recv_timeout(timeout).unwrap(), g);
    test.bridge.cleanup(Instant::now() + timeout);
    let report = test.owner().wait(|r| {
        r.events.iter().any(|e| {
            matches!(e, rv::Event::Spawn(t, role, _)
            if role == "worker:first" && r.marked(*t, "departed"))
        })
    });
    assert!(!cancel.load(Ordering::Acquire));
    assert!(!stopped.load(Ordering::Acquire));
    assert!(!workers.contains(g));
    assert_eq!(bytes.load(Ordering::Relaxed), 0);
    release.send(()).unwrap();
    workers
        .joined
        .wait_until("interrupted worker joined", timeout, |joined| {
            joined.contains(&g).then_some(())
        });
    if before_entry {
        assert!(!worker_log(&root, g).contains("queued"));
    }
    assert!(!report.has("worker failure logged"));
    assert!(!logs.lock().unwrap().iter().any(|line| {
        line.contains(root.to_str().unwrap()) && line.contains("Plugin worker first failed")
    }));
    assert!(!test
        .receiver::<ScreenInstruction>()
        .try_iter()
        .any(|(i, _)| matches!(i, ScreenInstruction::PluginNotify { .. })));
}

#[test]
fn manifest_worker_terminal_failures_are_local() {
    capture_history();
    for job in ["init", "crash", "fail", "exit", "busy-exit", "traffic"] {
        let (mode, roster) = if job == "init" {
            ("workers-init-error", "workers \"first\"")
        } else {
            ("workers", TWO)
        };
        let (_dir, root) = fixture(mode, roster);
        let socket = control(&root);
        let mut test = TestBridge::new();
        let id = start(&mut test, run(&root));
        let workers = registry(&test);
        let (g, bytes, _) = workers.worker_state("first");
        if job != "init" {
            let traffic = job == "traffic";
            let job = if traffic { "busy-exit" } else { job };
            post(&workers, "first", job);
            if job.ends_with("exit") {
                let path = receive(&socket);
                if job == "busy-exit" {
                    post(&workers, "first", "waiting");
                }
                workers.barrier(g);
                assert_eq!(
                    bytes.load(Ordering::Relaxed) > POST_OVERHEAD * 2,
                    job == "busy-exit"
                );
                if traffic {
                    // Always enqueue the next probe before the receive loop can block.
                    // A timeout-only exit detector would never run here.
                    fn enqueue(workers: Arc<Workers>, g: u64, deadline: Instant) {
                        let next = workers.clone();
                        workers.send(
                            g,
                            Message::Probe(Box::new(move || {
                                if Instant::now() < deadline {
                                    enqueue(next, g, deadline);
                                }
                            })),
                        );
                    }
                    enqueue(workers.clone(), g, Instant::now() + rv::default_timeout());
                    workers.barrier(g);
                }
                socket.send_to(b"x", root.join(path)).unwrap();
            }
        }
        failure(&test, id, "first");
        let path = root.join("plugin.kdl");
        let log = history(&path);
        let mut failures = log
            .lines()
            .filter(|line| line.contains("Plugin worker first failed"));
        let failure = failures.next().unwrap_or_else(|| panic!("{log}"));
        assert!(failures.next().is_none(), "{log}");
        if job == "exit" {
            assert!(
                failure.contains(&format!(
                    "[exec:{}] Plugin worker first failed",
                    path.display()
                )) && failure.contains("runner exited with exit status: 28"),
                "{failure}"
            );
        }
        assert!(!workers.contains(g));
        assert_eq!(bytes.load(Ordering::Relaxed), 0);
        assert!(workers
            .post("first", ClientId::new(1), "late".into(), String::new())
            .is_err());
        assert!(!worker_log(&root, g).contains("waiting"));
        if job != "init" {
            post(&workers, "second", "alive");
            let other = workers.worker_state("second").0;
            workers.barrier(other);
            assert!(worker_log(&root, other).contains("job 1 alive"));
        }
        update(&mut test, id);
        assert!(calls(&root).contains("ConfigWasWrittenToDisk"));
        test.bridge.unload_plugin(id).unwrap();
        test.settle(id);
        assert!(!test
            .receiver::<ScreenInstruction>()
            .try_iter()
            .any(|(i, _)| matches!(i, ScreenInstruction::PluginNotify { .. })));
    }
}

fn pause(
    test: &TestBridge,
) -> (
    crate::update_quiescence::Quiescence,
    crate::update_quiescence::PauseGate,
    Receiver<Result<(), String>>,
) {
    use crate::update_quiescence::{NativeTasks, Quiescence};
    let (tx, rx) = channels::unbounded();
    let pause = Quiescence::begin(
        "test".into(),
        &test.bridge,
        &SenderWithContext::new(tx),
        &NativeTasks::default(),
    )
    .unwrap();
    let crate::clipboard_history::Message::Pause(gate, ack) =
        rx.recv_timeout(rv::default_timeout()).unwrap().0
    else {
        panic!()
    };
    let (send, receive) = mpsc::channel();
    pause.reply_when_ready(send);
    ack.send(()).unwrap();
    (pause, gate, receive)
}

#[test]
fn manifest_worker_pause_later_disconnect_and_retry() {
    let (_dir, root) = fixture("workers", TWO);
    let socket = control(&root);
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    let workers = registry(&test);
    for name in ["first", "second"] {
        post(&workers, name, "busy-exit");
        post(&workers, name, "waiting");
        let g = workers.worker_state(name).0;
        assert_eq!(receive(&socket), format!("exit-{g}"));
        workers.barrier(g);
    }
    let (_attempt, gate, result) = pause(&test);
    let (first, second) =
        workers
            .pause_order
            .wait_until("both pause requests", rv::default_timeout(), |order| {
                (order.len() == 2).then(|| (order[0], order[1]))
            });
    // These probes follow Pause in each inbox and cannot run if either arrived early.
    workers.barrier(first);
    workers.barrier(second);
    let (healthy, failed) = if workers.worker_state("first").0 == first {
        ("first", "second")
    } else {
        ("second", "first")
    };
    let (_, bytes, _) = workers.worker_state(failed);
    socket
        .send_to(b"x", root.join(format!("exit-{second}")))
        .unwrap();
    failure(&test, id, failed);
    assert_eq!(bytes.load(Ordering::Relaxed), 0);
    assert_eq!(workers.generations().unwrap(), [first]);
    assert!(result.try_recv().is_err() && !gate.resumed());
    socket
        .send_to(b"y", root.join(format!("exit-{first}")))
        .unwrap();
    test.bridge
        .plugin_tick(id, first, tokio::sync::mpsc::channel(1).0);
    let error = result
        .recv_timeout(rv::default_timeout())
        .unwrap()
        .unwrap_err();
    assert!(error.contains("did not reach"), "{error}");
    assert!(gate.resumed());
    post(&workers, healthy, "after");
    workers.barrier(first);
    assert!(worker_log(&root, first).contains("job 2 waiting body 1\njob 3 after body 1"));
    let (retry, gate, result) = pause(&test);
    result.recv_timeout(rv::default_timeout()).unwrap().unwrap();
    post(&workers, healthy, "parked");
    assert!(!worker_log(&root, first).contains("parked"));
    retry.resume();
    assert!(gate.resumed());
    workers.barrier(first);
    assert!(worker_log(&root, first).contains("parked"));
    let (retire, gate, result) = pause(&test);
    result.recv_timeout(rv::default_timeout()).unwrap().unwrap();
    retire.retire(&test.bridge).unwrap();
    assert!(gate.retired());
}

#[test]
fn manifest_worker_reload_joins_before_replacement_and_drops_stale_delivery() {
    let (_dir, root) = fixture("workers", TWO);
    let mut test = TestBridge::new();
    let path = root.join("plugin.kdl");
    let processes = Arc::new(Mutex::new(HashMap::new()));
    let observed = processes.clone();
    let _guard = source::observe(&path, move |g, phase| {
        if let source::Phase::Ready(runtime) = phase {
            observed
                .lock()
                .unwrap()
                .insert(g, (runtime.interruption_handle(), runtime.reaped_status()));
        }
    });
    let id = start(&mut test, run(&root));
    let old = registry(&test);
    let (first, bytes, cancel_first) = old.worker_state("first");
    let (second, _, cancel_second) = old.worker_state("second");
    post(&old, "first", "timer");
    let messages = test.receiver::<PluginInstruction>();
    let deadline = Instant::now() + rv::default_timeout();
    let (actor, timer, reply) = loop {
        if let PluginInstruction::PluginReply(pid, client, g, event @ Event::Timer(_), reply) =
            messages
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
                .0
        {
            assert_eq!((pid, g), (id, first));
            break (client, event, reply);
        }
    };
    post(&old, "first", "hold");
    post(&old, "first", "stale");
    old.barrier(first);
    assert!(bytes.load(Ordering::Relaxed) > 2 * POST_OVERHEAD);
    post(&old, "second", "crash");
    failure(&test, id, "second");
    drop(_guard);
    let observed = Arc::new(OnceLock::new());
    let check = observed.clone();
    let previous = old.clone();
    let _guard = source::observe(&path, move |_, phase| {
        if matches!(phase, source::Phase::Ready(_)) {
            // The first replacement Ready precedes Initialize and Load.
            check.get_or_init(|| {
                let mut joined = previous.joined.lock().clone();
                joined.sort_unstable();
                (
                    joined,
                    cancel_first.load(Ordering::Acquire),
                    cancel_second.load(Ordering::Acquire),
                    processes
                        .lock()
                        .unwrap()
                        .values()
                        .all(|(_, status)| status().is_some()),
                )
            });
        }
    });
    test.bridge.reload_plugin_with_id(id).unwrap();
    test.finish_reload(id);
    assert_eq!(
        observed.get(),
        Some(&(vec![first, second], true, true, true))
    );
    assert_eq!(bytes.load(Ordering::Relaxed), 0);
    assert!(!worker_log(&root, first).contains("stale"));
    assert!(reply.claim().is_none());
    let new = registry(&test);
    assert_ne!(old.parent_generation, new.parent_generation);
    test.bridge
        .plugin_replies(
            id,
            first,
            vec![(actor, timer.clone(), Some(reply))],
            tokio::sync::mpsc::channel(1).0,
        )
        .unwrap();
    test.bridge
        .plugin_event(
            id,
            first,
            vec![(actor, timer)],
            tokio::sync::mpsc::channel(1).0,
        )
        .unwrap();
    test.bridge
        .plugin_tick(id, second, tokio::sync::mpsc::channel(1).0);
    test.settle(id);
    for g in new.generations().unwrap() {
        new.barrier(g);
        assert!(![first, second].contains(&g));
        let log = worker_log(&root, g);
        assert!(
            !log.contains("Timer") && !log.contains("tick") && !log.contains("job"),
            "{log}"
        );
    }
    assert_eq!(calls(&root).matches("load false").count(), 2);
    assert!(!test
        .receiver::<ScreenInstruction>()
        .try_iter()
        .any(|(i, _)| matches!(i, ScreenInstruction::PluginNotify { .. })));
}

#[test]
fn manifest_worker_partial_spawn_and_load_failure_join_started_threads() {
    for partial in [true, false] {
        let (_dir, root) = fixture("workers-load-crash", TWO);
        let mut test = TestBridge::new();
        let config = test.bridge.select_plugin(&run(&root)).unwrap();
        let context = test.selected_context(1, ClientId::new(1), config, false);
        let _obs = partial.then(|| {
            let obs = crate::background_worker::tests::Observations::new(&root.join("plugin.kdl"));
            obs.fail_spawn("second");
            obs
        });
        let error = format!("{:#}", test.load(context).unwrap_err());
        assert_eq!(error.contains("injected spawn failure"), partial, "{error}");
        assert_eq!(calls(&root).contains("load"), !partial);
        let started = if partial { 1 } else { 2 };
        let report = test.owner().wait(|r| {
            r.events
                .iter()
                .filter(|e| matches!(e, rv::Event::Joined(..)))
                .count()
                >= started
        });
        for name in ["first", "second"].iter().take(started) {
            assert_eq!(
                report.joined(report.id(&format!("worker:{name}"))),
                Some(true)
            );
        }
        assert!(test.bridge.all_plugin_ids().is_empty());
    }
}

#[test]
fn manifest_worker_each_peer_confirms_and_owns_its_roster() {
    let (_dir, root) = fixture("names-workers", TWO);
    fs::write(root.join("names.json"), r#"["first","second"]"#).unwrap();
    let mut test = TestBridge::new();
    test.connect(&[ClientId::new(1), ClientId::new(2)]);
    let (id, _) = test
        .bridge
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
    let registries = test.bridge.plugin_map.lock().unwrap().all_workers();
    assert_eq!(registries.len(), 2);
    assert_eq!(calls(&root).matches("names").count(), 2);
    let mut unique = HashSet::new();
    for workers in registries {
        assert!(unique.insert(workers.parent_generation));
        for name in ["first", "second"] {
            let g = workers.worker_state(name).0;
            workers.barrier(g);
            assert!(unique.insert(g));
            assert!(worker_log(&root, g).starts_with(&format!("worker {name} ")));
        }
    }
}

use crate::plugin_process::peer::{capture_history, history};
use yinz_types::cli::{PluginOperation as Op, PluginState, PluginStatus};

fn status(test: &mut TestBridge, id: PluginId) -> PluginStatus {
    let run = test.bridge.run_plugin_of_plugin_id(id).unwrap();
    let mut get = |op| {
        let mut request = lifecycle_request(op, &run);
        request.target = Some(format!("plugin_{id}"));
        test.bridge
            .plugin_request(request, ClientId::new(1))
            .unwrap()
            .plugins
            .into_iter()
            .find(|p| p.id == id)
            .unwrap()
    };
    let current = get(Op::Inspect);
    assert_eq!(get(Op::List), current);
    current
}

fn assert_running(current: &PluginStatus) {
    assert_eq!(current.state, PluginState::Running, "{current:?}");
    assert_eq!(current.latest_error, None);
    assert_eq!(current.runner_name.as_deref(), Some("script"));
    assert_eq!(current.runner_version.as_deref(), Some("2"));
    assert_eq!(current.protocol_version, Some(1));
}

#[test]
fn plugin_status_busy_copies_rekey_and_replacement() {
    let (_dir, root) = fixture("pane", "");
    let mut test = TestBridge::new();
    let [one, two, three] = [1, 2, 3].map(ClientId::new);
    let id = start(&mut test, run(&root));
    let map = test.bridge.plugin_map.clone();
    let instance = map
        .lock()
        .unwrap()
        .get_running_plugin(id, Some(one))
        .unwrap();
    {
        let _busy = instance.lock().unwrap();
        assert_running(&status(&mut test, id));
    }
    // A legacy test runtime can be registered without an accepted Ready.
    let (_, subscriptions) = map
        .lock()
        .unwrap()
        .get_running_plugin_and_subscriptions(id, one)
        .unwrap();
    let ready = instance.lock().unwrap().env_mut().runner.take();
    map.lock()
        .unwrap()
        .insert(id, one, instance.clone(), subscriptions.clone());
    assert_eq!(status(&mut test, id).runner_name, None);
    instance.lock().unwrap().env_mut().runner = ready;
    map.lock().unwrap().insert(id, one, instance, subscriptions);
    write(&root, "alternate", "");
    test.bridge.add_client(two).unwrap();
    test.finish_reload(id);
    let divergent = status(&mut test, id);
    assert_eq!(divergent.clients, [one, two]);
    assert_eq!(
        (
            divergent.runner_name,
            divergent.runner_version,
            divergent.protocol_version
        ),
        (None, None, None)
    );
    test.bridge.remove_client(two);
    test.wait_for_executor(id);
    assert!(map.lock().unwrap().rekey_client(id, one, three));
    let rekeyed = status(&mut test, id);
    assert_running(&rekeyed);
    assert_eq!(rekeyed.clients, [three]);
    assert!(map.lock().unwrap().rekey_client(id, three, one));
    let release = test.hold_executor(id);
    write(&root, "large", "");
    test.bridge.reload_plugin_with_id(id).unwrap();
    let pending = status(&mut test, id);
    release.send(()).unwrap();
    assert_eq!(pending.runner_name, None);
    test.finish_reload(id);
    let large = status(&mut test, id);
    let name = large.runner_name.unwrap();
    let version = large.runner_version.unwrap();
    assert!(version.contains("[elided]") && version.len() <= 256 && version.ends_with('山'));
    assert!(name.contains("[elided]") && name.len() <= 256 && name.ends_with('λ'));
}

#[test]
fn manifest_runner_peer_rejection_preserves_primary() {
    capture_history();
    for attach in [false, true] {
        let (_dir, root) = fixture("peer", "");
        let mut test = TestBridge::new();
        let [one, two] = [1, 2].map(ClientId::new);
        let id = if attach {
            let id = start(&mut test, run(&root));
            test.bridge.add_client(two).unwrap();
            test.wait_for_executor(id);
            let replay = test
                .receiver::<PluginInstruction>()
                .try_iter()
                .filter(|(i, _)| {
                    matches!(i,
                PluginInstruction::ApplyCachedEvents{plugin_ids,..} if plugin_ids.contains(&id))
                })
                .count();
            assert_eq!(replay, 1);
            test.finish_reload(id);
            id
        } else {
            start_clients(&mut test, run(&root), &[one, two])
        };
        assert!(!test
            .bridge
            .cached_events_for_pending_plugins
            .contains_key(&id));
        let current = status(&mut test, id);
        assert_running(&current);
        assert_eq!(current.clients, [one]);
        update(&mut test, id);
        assert!(calls(&root).contains("ConfigWasWrittenToDisk"));
        let path = root.join("plugin.kdl");
        let log = history(&path);
        let failures: Vec<_> = log
            .lines()
            .filter(|line| line.contains("offers protocol"))
            .collect();
        assert_eq!(failures.len(), 1, "{log}");
        let failure = failures[0];
        for part in [
            "[exec:",
            "peer client",
            "offers protocol [1]",
            "runner script 2 selected protocol 42",
            "READY_STDERR_SUFFIX",
        ] {
            assert!(failure.contains(part), "{log}");
        }
        assert_eq!(failure.matches("[plugin-source:").count(), 1);
    }
}

#[test]
fn manifest_runner_attachment_missing_render_has_one_source() {
    capture_history();
    let (_dir, root) = fixture("pane", "pane");
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    write(&root, "no-render", "pane");
    test.bridge.add_client(ClientId::new(2)).unwrap();
    test.finish_reload(id);

    let current = status(&mut test, id);
    assert_running(&current);
    assert_eq!(current.clients, [ClientId::new(1)]);
    let path = root.join("plugin.kdl");
    let log = history(&path);
    let mut failures = log.lines().filter(|line| line.contains("peer client"));
    let failure = failures.next().unwrap_or_else(|| panic!("{log}"));
    assert!(failures.next().is_none(), "{log}");
    assert_eq!(failure.matches("[plugin-source:").count(), 1, "{failure}");
    assert!(
        failure.contains(&format!("[exec:{}] plugin {id}", path.display())),
        "{failure}"
    );
    assert!(
        failure.contains("peer client 2 failed")
            && failure.contains("runner script 2 lacks capability render"),
        "{failure}"
    );
}

#[test]
fn manifest_runner_exit_during_before_close() {
    capture_history();
    for reload in [false, true] {
        let (_dir, root) = fixture("close", "");
        let disposed = Watched::new(false);
        let observed = disposed.clone();
        let _probe = discovery::observe(&root.join("plugin.kdl"), move |_, _, _, event| {
            if event == discovery::Event::Disposed {
                *observed.lock() = true;
            }
        });
        let mut test = TestBridge::new();
        let id = start(&mut test, run(&root));
        if reload {
            write(&root, "pane", "");
            test.bridge.reload_plugin_with_id(id).unwrap();
            test.finish_reload(id);
            assert_running(&status(&mut test, id));
        } else {
            test.bridge.unload_plugin(id).unwrap();
        }
        disposed.wait_until("retired after BeforeClose", rv::default_timeout(), |done| {
            done.then_some(())
        });
        let path = root.join("plugin.kdl");
        let log = history(&path);
        assert!(
            log.lines()
                .any(|line| line.contains(&format!("[exec:{}]", path.display()))
                    && line.contains("BeforeClose failed")
                    && line.contains("exit status: 27")
                    && line.contains("CLOSE_EXIT_SUFFIX")),
            "{log}"
        );
        assert!(!calls(&root).contains("unload"));
    }
}

#[test]
fn manifest_runner_runtime_exit_reaches_status_and_history() {
    capture_history();
    let (_dir, root) = fixture("crash", "");
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    update(&mut test, id);
    let (generation, instance, error) = test
        .receiver::<PluginInstruction>()
        .try_iter()
        .find_map(|(i, _)| match i {
            PluginInstruction::PluginFailed {
                generation,
                instance_id,
                error,
                failed_to_load: false,
                ..
            } => Some((generation, instance_id, error)),
            _ => None,
        })
        .unwrap();
    test.bridge
        .plugin_failed(id, None, generation, instance, error, false)
        .unwrap();
    let current = status(&mut test, id);
    assert_eq!(current.state, PluginState::Failed);
    assert_eq!(current.runner_name, None);
    let log = history(&root.join("plugin.kdl"));
    assert_eq!(
        log.matches("[stderr] partial-UPDATE_EXIT_SUFFIX").count(),
        1,
        "{log}"
    );
    for text in [current.latest_error.unwrap(), log] {
        assert!(
            text.contains("exit status: 28") && text.contains("UPDATE_EXIT_SUFFIX"),
            "{text}"
        );
    }
}

#[test]
fn manifest_runner_no_surviving_peer_propagates_once() {
    capture_history();
    let (_dir, root) = fixture("reject", "");
    let mut test = TestBridge::new();
    let [one, two, three] = [1, 2, 3].map(ClientId::new);
    test.connect(&[one, two, three]);
    // Skip the disconnected primary. Both remaining copies reach Hello.
    test.bridge
        .reserve_client(one)
        .store(true, Ordering::Release);
    let (id, _) = test
        .bridge
        .load_plugin(
            &Some(run(&root)),
            None,
            Size::default(),
            None,
            false,
            Some(one),
            shown(),
        )
        .unwrap();
    test.finish_failed_reload(id);
    let failed = status(&mut test, id);
    assert_eq!(failed.state, PluginState::Failed);
    assert!(failed.clients.is_empty());
    assert_eq!(failed.runner_name, None);
    let error = failed.latest_error.unwrap();
    assert!(
        error.contains("no available primary") && error.contains("READY_STDERR_SUFFIX"),
        "{error}"
    );
    let log = history(&root.join("plugin.kdl"));
    assert_eq!(log.matches("offers protocol [1]").count(), 2, "{log}");
    assert_eq!(log.matches("no available primary").count(), 1, "{log}");
}

#[test]
fn manifest_runner_exec_multiline_output_and_stderr() {
    capture_history();
    let (_dir, root) = fixture("logs", "");
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    let path = root.join("plugin.kdl");
    let log = history(&path);
    for label in ["output", "second", "diagnostic", "stderr"] {
        let token = format!("{label}-one argument");
        let line = log
            .lines()
            .find(|line| line.contains(&token))
            .unwrap_or_else(|| panic!("{log}"));
        assert!(
            line.contains(&format!("[exec:{}]", path.display())),
            "{line}"
        );
    }
    assert_running(&status(&mut test, id));
}

#[test]
fn manifest_runner_rejected_attachment_without_survivor() {
    capture_history();
    for delayed in [false, true] {
        let (_dir, root) = fixture("reject", "");
        let mut test = TestBridge::new();
        let [one, two, three] = [1, 2, 3].map(ClientId::new);
        test.connect(&[one]);
        let (id, _) = test
            .bridge
            .load_plugin(
                &Some(run(&root)),
                None,
                Size::default(),
                None,
                false,
                Some(one),
                shown(),
            )
            .unwrap();
        test.finish_failed_reload(id);
        let initial = status(&mut test, id);
        assert_eq!(initial.state, PluginState::Failed);
        assert_eq!(initial.pane, Some(false));
        assert!(initial
            .latest_error
            .unwrap()
            .contains("READY_STDERR_SUFFIX"));

        let instructions = test.receiver::<PluginInstruction>();
        let attach = |test: &mut TestBridge, client| {
            test.bridge.add_client(client).unwrap();
            test.wait_for_executor(id);
            instructions
                .try_iter()
                .find_map(|(instruction, _)| match instruction {
                    PluginInstruction::ApplyCachedEvents {
                        load_id,
                        plugin_ids,
                        ..
                    } if plugin_ids.contains(&id) => Some(load_id),
                    _ => None,
                })
                .unwrap()
        };
        let replay = |test: &mut TestBridge, load| {
            test.bridge
                .apply_cached_events_for_load(
                    load,
                    vec![id],
                    false,
                    tokio::sync::mpsc::channel(1).0,
                )
                .unwrap();
            test.wait_for_executor(id);
        };
        let rejected = attach(&mut test, two);
        if !delayed {
            replay(&mut test, rejected);
            let failed = status(&mut test, id);
            assert_eq!(failed.state, PluginState::Failed);
            assert!(failed.clients.is_empty());
            assert_eq!(failed.runner_name, None);
            let error = failed.latest_error.unwrap();
            for part in [
                "peer client",
                "exec",
                "offers protocol [1]",
                "runner script 2 selected protocol 42",
                "READY_STDERR_SUFFIX",
            ] {
                assert!(error.contains(part), "{error}");
            }
        }

        write(&root, "logs", "");
        let recovery = attach(&mut test, three);
        assert_eq!(rejected, recovery);
        if delayed {
            // The replacement is already registered when the rejection reaches the bridge.
            replay(&mut test, rejected);
            assert_running(&status(&mut test, id));
        }
        replay(&mut test, recovery);
        let current = status(&mut test, id);
        assert_running(&current);
        assert_eq!(current.clients, [three]);
        assert!(!test
            .bridge
            .cached_events_for_pending_plugins
            .contains_key(&id));
        let path = root.join("plugin.kdl");
        let log = history(&path);
        assert_eq!(log.matches("offers protocol [1]").count(), 2, "{log}");
        assert!(
            log.lines()
                .any(|line| line.contains(&format!("[exec:{}]", path.display()))
                    && line.contains("peer client")
                    && line.contains("READY_STDERR_SUFFIX")),
            "{log}"
        );
    }
}

#[test]
fn manifest_runner_split_stderr_across_successful_calls() {
    capture_history();
    let (_dir, root) = fixture("split", "");
    let path = root.join("plugin.kdl");
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    let loaded = history(&path);
    assert!(loaded.contains("[stderr] first line"), "{loaded}");
    assert!(!loaded.contains("[stderr] split-"), "{loaded}");
    update(&mut test, id);
    let updated = history(&path);
    assert!(updated.contains("[stderr] split-é"), "{updated}");
    assert!(!updated.contains("last fragment"), "{updated}");
    write(&root, "pane", "");
    test.bridge.reload_plugin_with_id(id).unwrap();
    test.finish_reload(id);
    let log = history(&path);
    let lines: Vec<_> = log
        .lines()
        .filter(|line| line.contains("[stderr]"))
        .collect();
    assert_eq!(lines.len(), 3, "{log}");
    for (line, expected) in lines.iter().zip(["first line", "split-é", "last fragment"]) {
        assert!(
            line.contains(&format!("[exec:{}]", path.display())) && line.ends_with(expected),
            "{line}"
        );
    }
}

fn queue_build(test: &mut TestBridge, run: RunPlugin) -> PluginId {
    test.bridge
        .load_plugin(
            &Some(run),
            None,
            Size { rows: 5, cols: 40 },
            None,
            false,
            Some(ClientId::new(1)),
            shown(),
        )
        .unwrap()
        .0
}

fn failed_build(test: &mut TestBridge, root: &Path) -> String {
    test.connect(&[ClientId::new(1)]);
    let id = queue_build(test, run(root));
    test.finish_failed_reload(id);
    test.bridge.latest_plugin_errors[&id].clone()
}

fn pump_build(test: &mut TestBridge, release: bool) {
    let bus = test.receiver::<PluginInstruction>();
    let deadline = Instant::now() + rv::default_timeout();
    loop {
        match bus
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
            .0
        {
            PluginInstruction::ManifestPrepared(ticket) => {
                test.bridge.manifest_prepared(ticket).unwrap();
                if !release {
                    return;
                }
            },
            PluginInstruction::ManifestReleased(ticket) => {
                test.bridge.manifest_released(ticket);
                if release {
                    return;
                }
            },
            PluginInstruction::PluginFailed { error, .. } => panic!("{error}"),
            PluginInstruction::PluginTick(id, _, generation) => {
                test.bridge
                    .plugin_tick(id, generation, tokio::sync::mpsc::channel(1).0)
            },
            _ => {},
        }
    }
}

fn compiler(root: &Path, script: &str) {
    fs::write(
        root.join("plugin.kdl"),
        r#"runner "exec"
build "./make"
command "./artifact"
pane
permissions "ReadApplicationState"
"#,
    )
    .unwrap();
    yinz_test_support::write_manifest_build(root, script);
}

const COMPILE: &str = r#"set -eu
echo built >> builds
printf '#!/bin/sh\nexec ./peer manifest-pane %s\n' "$(cat source)" > next
chmod +x next
mv next artifact"#;

#[test]
fn a_prepared_build_starts_for_both_initial_clients() {
    let (_dir, root) = fixture("pane", "");
    compiler(&root, COMPILE);
    fs::write(root.join("source"), "first").unwrap();
    let clients = [1, 2].map(ClientId::new);
    let mut test = TestBridge::new();
    let id = start_clients(&mut test, run(&root), &clients);
    let current = status(&mut test, id);
    assert_running(&current);
    assert_eq!(current.clients, clients);
    assert_eq!(fs::read_to_string(root.join("builds")).unwrap(), "built\n");
}

#[test]
fn manifest_build_failure_never_starts_stale_output() {
    let logs = description::capture();
    for (body, message) in [
        ("echo broken >&2; exit 27", "27"),
        ("mkdir artifact", "regular file"),
        ("", "./make"),
    ] {
        let (_dir, root) = fixture("pane", "pane");
        compiler(&root, body);
        if body.is_empty() {
            fs::remove_file(root.join("make")).unwrap();
        }
        if !body.contains("mkdir") {
            yinz_test_support::write_warm_script(&root.join("artifact"), "echo stale > calls");
        }
        let error = failed_build(&mut TestBridge::new(), &root);
        let marker = yinz_plugin_authoring::LogIdentity::manifest(
            &run(&root).location,
            &root.join("plugin.kdl"),
        )
        .marker();
        let lines = std::mem::take(&mut *logs.lock().unwrap());
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with(&marker) && line.contains(message)),
            "{lines:?}"
        );
        if body.contains("broken") {
            assert!(
                lines.contains(&format!("{marker} build stderr: broken")),
                "{lines:?}"
            );
        }
        assert!(
            error.contains(message) && error.contains("plugin-source:"),
            "{error}"
        );
        assert!(!root.join("calls").exists());
    }
}

/// A panic in the build worker ends the load like a failed build. Without a result the load
/// stayed pending, so the plugin was loading for good and no session update could start.
#[test]
fn manifest_build_panic_fails_the_load() {
    let (_dir, root) = fixture("pane", "pane");
    compiler(&root, COMPILE);
    let mut test = TestBridge::new();
    test.bridge.registry = Arc::new(crate::runner_registry::RunnerRegistry(
        Default::default(),
        || panic!("the build worker broke"),
    ));
    let error = failed_build(&mut test, &root);
    assert!(error.contains("the build worker broke"), "{error}");

    let id = *test.bridge.latest_plugin_errors.keys().next().unwrap();
    pump_build(&mut test, true);
    let screen = test.receiver::<ScreenInstruction>();
    let _ = screen.try_iter().count();
    test.bridge.check_loads(vec![id]);
    assert!(
        screen.try_iter().any(|(instruction, _)| {
            matches!(instruction, ScreenInstruction::PluginLoadsEnded(ended) if ended == [id])
        }),
        "the load must have ended"
    );
}

#[test]
fn manifest_build_failed_start_keeps_assignment_until_stop() {
    use yinz_types::cli::{PluginOperation as Op, PluginState};

    for retry in [false, true] {
        let (_dir, root) = fixture("pane", "pane");
        compiler(&root, "exit 27");
        let mut test = TestBridge::new();
        let client = ClientId::new(1);
        test.connect(&[client]);
        let id = queue_build(&mut test, run(&root));
        test.finish_failed_reload(id);
        pump_build(&mut test, true);
        let request = |operation| yinz_types::cli::PluginRequest {
            target: Some(format!("plugin_{id}")),
            fallback: None,
            ..lifecycle_request(operation, &run(&root))
        };
        let status = test
            .bridge
            .plugin_request(request(Op::Inspect), client)
            .unwrap();
        assert_eq!(status.plugins[0].state, PluginState::Failed);
        assert!(test.bridge.plugin_executor.registered(id));
        assert!(!root.join("calls").exists());

        if retry {
            compiler(&root, COMPILE);
            fs::write(root.join("source"), "retry").unwrap();
            test.bridge
                .plugin_request(request(Op::Reload), client)
                .unwrap();
            pump_build(&mut test, true);
            test.finish_reload(id);
            assert!(calls(&root).contains("init retry"));
            assert!(test.bridge.plugin_executor.registered(id));
        }
        let stopped = test
            .bridge
            .plugin_request(request(Op::Stop), client)
            .unwrap();
        assert_eq!(stopped.plugins[0].state, PluginState::Stopped);
        test.owner()
            .wait(|report| report.has("plugin unregistered"));
        assert!(!test.bridge.plugin_executor.registered(id));
        assert!(test.bridge.run_plugin_of_plugin_id(id).is_none());
    }
}

#[test]
fn manifest_build_live_reload_refusal_failure_retry_and_attachment() {
    use yinz_types::cli::{PluginOperation as Op, PluginState};
    let (_dir, root) = fixture("pane", "pane");
    fs::write(root.join("source"), "old").unwrap();
    compiler(&root, COMPILE);
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    pump_build(&mut test, true);
    let (_other_dir, other) = fixture("pane", "pane\npermissions \"ReadApplicationState\"");
    let other_id = start(&mut test, run(&other));
    let original = test.instance_id(id, ClientId::new(1));
    let events = FileEvents::new(&root);
    compiler(
        &root,
        "echo started > entered\nwait_for_file release\nexit 42",
    );
    test.bridge.reload_plugin_with_id(id).unwrap();
    events.wait("compiler entered", || root.join("entered").exists());
    for error in [
        test.bridge.reload_plugin_with_id(id).unwrap_err(),
        test.bridge.reload_plugin(&run(&root)).unwrap_err(),
        test.bridge
            .plugin_request(lifecycle_request(Op::Reload, &run(&root)), ClientId::new(1))
            .unwrap_err(),
    ] {
        assert!(
            error.to_string().contains("build already in progress"),
            "{error}"
        );
    }
    assert!(
        test.bridge.pending_plugin_reloads.is_empty()
            && test.bridge.pending_plugin_id_reloads.is_empty()
    );
    update(&mut test, id);
    assert!(frames(&mut test, id).contains(&"size old edited".into()));
    update(&mut test, other_id);
    assert!(frames(&mut test, other_id).contains(&"size one argument edited".into()));
    fs::write(root.join("release"), "").unwrap();
    pump_build(&mut test, true);
    for reason in ["42", "./make", "existing regular file"] {
        if reason == "./make" {
            fs::remove_file(root.join("make")).unwrap();
            test.bridge.reload_plugin_with_id(id).unwrap();
        } else if reason == "existing regular file" {
            compiler(&root, "rm artifact");
            test.bridge.reload_plugin_with_id(id).unwrap();
            pump_build(&mut test, true);
        }
        let status = test
            .bridge
            .plugin_request(
                lifecycle_request(Op::Inspect, &run(&root)),
                ClientId::new(1),
            )
            .unwrap()
            .plugins
            .remove(0);
        assert_eq!(status.state, PluginState::Running);
        assert!(
            status.latest_error.as_deref().unwrap().contains(reason),
            "{status:?}"
        );
        assert!(!calls(&root).contains("unload"));
        assert_eq!(test.instance_id(id, ClientId::new(1)), original);
        let before = calls(&root);
        update(&mut test, id);
        assert!(calls(&root)[before.len()..].contains("ConfigWasWrittenToDisk"));
    }
    compiler(&root, COMPILE);
    fs::write(root.join("source"), "new").unwrap();
    test.bridge.reload_plugin_with_id(id).unwrap();
    pump_build(&mut test, true);
    test.finish_reload(id);
    assert!(!test.bridge.builds.errors.contains_key(&id));
    let log = calls(&root);
    assert!(
        log.find("BeforeClose").unwrap() < log.find("unload").unwrap()
            && log.find("unload").unwrap() < log.find("init new").unwrap(),
        "{log}"
    );
    assert_eq!(log.matches("unload").count(), 1);
    test.bridge.add_client(ClientId::new(2)).unwrap();
    pump_build(&mut test, true);
    test.finish_reload(id);
    assert_eq!(calls(&root).matches("init new").count(), 2);
    assert_eq!(
        fs::read_to_string(root.join("builds"))
            .unwrap()
            .lines()
            .count(),
        3
    );
}

#[test]
fn manifest_build_serializes_through_primary_and_peer_handoff() {
    let (_dir, root) = fixture("pane", "pane");
    compiler(
        &root,
        &format!("if [ -f builds ]; then echo two; else echo one; fi > source\n{COMPILE}"),
    );
    let mut test = TestBridge::new();
    test.connect(&[ClientId::new(1), ClientId::new(2)]);
    let first = queue_build(&mut test, run(&root));
    let gate = test.hold_executor(first);
    let second = queue_build(
        &mut test,
        run(&root).with_configuration(BTreeMap::from([("variant".into(), "2".into())])),
    );
    pump_build(&mut test, false);
    assert_eq!(fs::read_to_string(root.join("source")).unwrap(), "one\n");
    let seen = Watched::new((false, false));
    let barrier = seen.clone();
    let _probe = source::observe(&root.join("plugin.kdl"), move |_, phase| {
        if matches!(phase, source::Phase::Ready(_)) && !barrier.get().0 {
            barrier.lock().0 = true;
            barrier.wait_until("release primary before peers", rv::default_timeout(), |s| {
                s.1.then_some(())
            });
        }
    });
    gate.send(()).unwrap();
    seen.wait_until("primary Ready", rv::default_timeout(), |s| {
        s.0.then_some(())
    });
    assert_eq!(fs::read_to_string(root.join("source")).unwrap(), "one\n");
    test.bridge.add_client(ClientId::new(3)).unwrap();
    seen.lock().1 = true;
    pump_build(&mut test, true);
    test.finish_reload(first);
    pump_build(&mut test, true);
    test.finish_reload(second);
    let log = calls(&root);
    let labels = log
        .lines()
        .filter_map(|l| {
            l.strip_prefix("init ")
                .and_then(|s| s.split_whitespace().next())
        })
        .collect::<Vec<_>>();
    assert_eq!(labels, ["one", "one", "one", "two", "two", "two"], "{log}");
    assert_eq!(
        fs::read_to_string(root.join("builds")).unwrap(),
        "built\nbuilt\n"
    );
}

#[test]
fn manifest_build_stop_and_shutdown_cancel_and_ignore_completion() {
    for stop in [true, false] {
        let (_dir, root) = fixture("pane", "pane");
        compiler(&root, "echo $$ > pid\nwait_for_file release");
        let events = FileEvents::new(&root);
        let mut test = TestBridge::new();
        test.connect(&[ClientId::new(1)]);
        let id = queue_build(&mut test, run(&root));
        let pid = || {
            fs::read_to_string(root.join("pid"))
                .ok()?
                .trim()
                .parse::<i32>()
                .ok()
        };
        events.wait("active compiler", || pid().is_some());
        if stop {
            test.bridge.unload_plugin(id).unwrap();
        } else {
            test.bridge.cleanup(Instant::now() + rv::default_timeout());
            assert_eq!(unsafe { libc::kill(pid().unwrap(), 0) }, -1);
        }
        pump_build(&mut test, false);
        assert_eq!(unsafe { libc::kill(pid().unwrap(), 0) }, -1);
        assert!(test.bridge.run_plugin_of_plugin_id(id).is_none());
        assert!(!root.join("calls").exists());
    }
}

const GIT_BASE: &str = "runner \"example\"\nentrypoint \"entry.data\"\npane\n";
const BUILD_REPO: &str = "https://example.invalid/fixture.git";

fn git(path: &str) -> RunPlugin {
    RunPlugin {
        location: RunPluginLocation::Git(yinz_types::input::git_plugin::GitPlugin {
            repo: BUILD_REPO.into(),
            entrypoint: path.into(),
            revision: None,
        }),
        ..Default::default()
    }
}

fn installed_build() -> (TestBridge, PathBuf, PathBuf, String) {
    use sha2::{Digest, Sha256};
    let mut test = TestBridge::new();
    // Seed the installed selector directly. No Git command or network is required.
    let repo = BUILD_REPO;
    let key = Sha256::digest(format!("{repo}\0None"))
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let installation = test
        .bridge
        .yinz_data_dir
        .join("plugin-repositories")
        .join(key);
    let revision = "a".repeat(40);
    let selected = PathBuf::from("revisions").join(&revision);
    let root = installation.join(&selected).join("tools");
    fs::create_dir_all(&root).unwrap();
    std::os::unix::fs::symlink(&selected, installation.join("current")).unwrap();
    let root = root.canonicalize().unwrap();
    fs::copy(
        std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap(),
        root.join("peer"),
    )
    .unwrap();
    let table = yinz_config::config::Config::from_kdl(
        &format!(
            r#"plugin_runners {{ example "{}" "manifest-configured" "git"; }}"#,
            root.join("peer").display()
        ),
        None,
    )
    .unwrap()
    .plugin_runners;
    test.bridge.registry = Arc::new(crate::runner_registry::RunnerRegistry(
        table,
        std::env::vars_os,
    ));
    let manifest = root.join("plugin.kdl");
    fs::write(&manifest, format!("{GIT_BASE}build \"./make\"\n")).unwrap();
    yinz_test_support::write_warm_script(&root.join("make"), "pwd -P > entry.data");
    (test, root, installation, revision)
}

#[test]
fn manifest_build_selected_git_admission_differs_from_invalid_sibling() {
    let (mut test, root, installation, revision) = installed_build();
    let selected = PathBuf::from("revisions").join(&revision);
    let manifest = root.join("plugin.kdl");
    let id = start(&mut test, git("tools/plugin.kdl"));
    pump_build(&mut test, true);
    assert_eq!(
        fs::read_to_string(root.join("entry.data")).unwrap().trim(),
        root.to_str().unwrap()
    );
    let config = test.bridge.plugin_config_of_plugin_id(id).unwrap();
    assert_eq!(config.installed_commit, Some(revision));
    let original = test.instance_id(id, ClientId::new(1));
    fs::remove_file(root.join("make")).unwrap();
    test.bridge.reload_plugin_with_id(id).unwrap();
    pump_build(&mut test, false);
    assert_eq!(test.instance_id(id, ClientId::new(1)), original);
    let message = &test.bridge.builds.errors[&id];
    assert!(
        message.contains("git://") && message.contains("./make"),
        "{message}"
    );
    fs::write(&manifest, GIT_BASE).unwrap();
    fs::write(
        root.parent().unwrap().join("plugin.kdl"),
        "runner \"exec\"\ncommand \"./out\"\nbuild \"./missing\"\n",
    )
    .unwrap();
    test.bridge
        .plugin_aliases
        .lock()
        .unwrap()
        .aliases
        .insert("sibling".into(), git("plugin.kdl"));
    let gate = test.hold_executor(id);
    test.bridge.reload_plugin_with_id(id).unwrap();
    test.bridge.add_client(ClientId::new(2)).unwrap();
    joining_key(&mut test, id, 2, 'b');
    joining_pipe(&mut test, id, 2, "during-selection");
    pump_build(&mut test, false);
    test.bridge.add_client(ClientId::new(3)).unwrap();
    joining_pipe(&mut test, id, 3, "during-cleanup");
    gate.send(()).unwrap();
    test.finish_failed_reload(id);
    assert!(test.bridge.latest_plugin_errors[&id].contains("./missing"));
    let mut outcomes = test.pipe_outcomes();
    outcomes.sort_by_key(|(name, _)| name.clone());
    assert_eq!(outcomes.len(), 2);
    for ((pipe, result), expected) in outcomes
        .into_iter()
        .zip(["during-cleanup", "during-selection"])
    {
        assert_eq!(pipe, expected);
        assert!(result.unwrap_err().contains("./missing"));
    }
    assert!(test.bridge.attaching.is_empty());
    assert!(!test.bridge.pending_pipes.has_recipient(id));
    assert_eq!(calls(&root).matches("init git").count(), 1);
    assert!(!test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .has_available_instance(id));
    assert_eq!(
        fs::read_link(installation.join("current")).unwrap(),
        selected
    );
}

#[test]
fn manifest_build_failed_reload_retains_registrations() {
    let (_dir, root) = fixture("register-old", REGISTRATION_GRANTS);
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    let screen = test.receiver::<ScreenInstruction>();
    let server = test.receiver::<ServerInstruction>();
    assert!(screen
        .try_iter()
        .any(|(i, _)| matches!(i,ScreenInstruction::InterceptKeyPresses(pid,_) if pid == id)));
    let original = test.instance_id(id, ClientId::new(1));
    compiler(&root, "exit 24");
    test.bridge.reload_plugin_with_id(id).unwrap();
    pump_build(&mut test, true);
    assert_eq!(test.instance_id(id, ClientId::new(1)), original);
    assert!(!screen.try_iter().any(|(i,_)|matches!(i,ScreenInstruction::ClearKeyPressesIntercepts(pid,_) | ScreenInstruction::ClearAllPluginHighlights(pid) if pid == id)));
    assert!(!server
        .try_iter()
        .any(|(i, _)| matches!(i,ServerInstruction::ResetManifestKeybinds(pid) if pid == id)));
}

#[test]
fn manifest_build_attach_disconnect_and_rejection_release_queue() {
    let (_dir, root) = fixture("pane", "pane");
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    let original = test.instance_id(id, ClientId::new(1));
    compiler(&root, "echo entered > started\nwait_for_file release");
    let events = FileEvents::new(&root);
    test.bridge.add_client(ClientId::new(2)).unwrap();
    events.wait("attach compiler", || root.join("started").exists());
    assert!(test.bridge.reload_plugin_with_id(id).is_err());
    assert!(!test
        .bridge
        .cached_events_for_pending_plugins
        .contains_key(&id));
    joining_pipe(&mut test, id, 2, "joining");
    test.bridge.add_client(ClientId::new(4)).unwrap();
    joining_pipe(&mut test, id, 4, "deferred");
    test.bridge.remove_client(ClientId::new(4));
    assert_eq!(test.pipe_failures(), ["deferred"]);
    assert!(test.bridge.pending_pipes.has_recipient(id));
    test.bridge.remove_client(ClientId::new(2));
    pump_build(&mut test, false);
    assert_eq!(test.pipe_failures(), ["joining"]);
    assert_eq!(test.instance_id(id, ClientId::new(1)), original);
    fs::write(root.join("source"), "fresh").unwrap();
    compiler(&root, COMPILE);
    test.bridge.plugin_executor.unregister_plugin(id);
    test.bridge.add_client(ClientId::new(3)).unwrap();
    pump_build(&mut test, true);
    assert!(test.bridge.check_build(id).is_ok());
    assert_eq!(test.instance_id(id, ClientId::new(1)), original);
    test.bridge.plugin_executor.register_plugin(id);
    test.finish_reload(id);
    assert!(!calls(&root).contains("init fresh"));
}

fn joining_pipe(test: &mut TestBridge, id: PluginId, client: u32, name: &str) {
    test.bridge
        .pipe_messages(
            vec![(
                Some(id),
                Some(ClientId::new(client)),
                PipeMessage::new(PipeSource::Cli(name.into()), name, &None, &None, true),
            )],
            tokio::sync::mpsc::channel(1).0,
            None,
        )
        .unwrap();
    assert!(test.bridge.pending_pipes.has_recipient(id));
}

fn joining_key(test: &mut TestBridge, id: PluginId, client: u32, ch: char) {
    use yinz_types::keys::{BareKey, KeyWithModifier};
    test.bridge
        .update_plugins(
            vec![(
                Some(id),
                Some(ClientId::new(client)),
                Event::Key(KeyWithModifier::new(BareKey::Char(ch))),
            )],
            tokio::sync::mpsc::channel(1).0,
        )
        .unwrap();
}

#[test]
fn manifest_build_rejected_staged_peer_settles_once() {
    rejected_staged_peer(false);
}

#[test]
fn manifest_build_rejected_staged_peer_replaces_private_progress() {
    rejected_staged_peer(true);
}

fn rejected_staged_peer(join_at_ready: bool) {
    capture_history();
    let (_dir, root) = fixture("peer", "pane");
    compiler(&root, "echo built >> builds");
    yinz_test_support::write_warm_script(
        &root.join("artifact"),
        "exec ./peer manifest-peer staged",
    );
    let mut test = TestBridge::new();
    let [one, two] = [1, 2].map(ClientId::new);
    test.connect(&[one]);
    let id = queue_build(&mut test, run(&root));
    let ready = Watched::new((false, false));
    let barrier = ready.clone();
    let _probe = source::observe(&root.join("plugin.kdl"), move |_, phase| {
        if join_at_ready && matches!(phase, source::Phase::Ready(_)) {
            barrier.lock().0 = true;
            barrier.wait_until("release primary", rv::default_timeout(), |s| {
                s.1.then_some(())
            });
        }
    });
    // Join before build completion or after pane declaration, both before the peer snapshot.
    if join_at_ready {
        pump_build(&mut test, false);
        ready.wait_until("primary Ready", rv::default_timeout(), |s| {
            s.0.then_some(())
        });
    }
    test.bridge.add_client(two).unwrap();
    joining_key(&mut test, id, 2, 'b');
    joining_pipe(&mut test, id, 2, "rejected");
    ready.lock().1 = true;
    let bus = test.receiver::<PluginInstruction>();
    let deadline = Instant::now() + rv::default_timeout();
    loop {
        match bus
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
            .0
        {
            PluginInstruction::ManifestPrepared(ticket) => {
                test.bridge.manifest_prepared(ticket).unwrap()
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
                        tokio::sync::mpsc::channel(1).0,
                    )
                    .unwrap();
            },
            PluginInstruction::ManifestReleased(ticket) => {
                test.bridge.manifest_released(ticket);
                break;
            },
            PluginInstruction::PluginFailed { error, .. } => panic!("{error}"),
            _ => {},
        }
    }
    test.settle(id);
    assert!(test.bridge.check_build(id).is_ok());
    assert!(test.bridge.attaching.is_empty());
    assert!(!test.bridge.pending_pipes.has_recipient(id));
    assert_eq!(test.pipe_failures(), ["rejected"]);
    assert_eq!(fs::read_to_string(root.join("builds")).unwrap(), "built\n");
    let log = history(&root.join("plugin.kdl"));
    assert_eq!(log.matches("offers protocol").count(), 1, "{log}");
    assert!(log.contains("READY_STDERR_SUFFIX"), "{log}");
    assert_eq!(status(&mut test, id).clients, [one]);
    assert!(!calls(&root).contains("Key"));
    if join_at_ready {
        let indications = attachment_indications(&test, id);
        let [progress, failure] = indications.as_slice() else {
            panic!("expected private progress then failure: {indications:?}");
        };
        assert_eq!(progress, &(two, format!("Building plugin_{id}")));
        assert_eq!(failure.0, two);
        assert!(failure.1.contains("failed to start"), "{failure:?}");
        assert!(failure
            .1
            .contains(&format!("yinz plugins reload plugin_{id}")));
        update(&mut test, id);
        assert!(frames_by_client(&mut test, id).contains(&(one, "size staged edited".into())));
    }
}

/// A client attaching to a detached session takes over a plugin that is still building or
/// starting for the departed creator. Without one, the creator's instance keeps running.
#[test]
fn manifest_build_joining_client_replaces_a_departed_creators_instance() {
    let creator = ClientId::new(1);
    let client = ClientId::new(2);
    for reload in [false, true] {
        for join in ["never", "during the build", "during startup"] {
            let case = format!("reload {reload}, join {join}");
            let (_dir, root) = fixture("pane", "pane");
            let mut test = TestBridge::new();
            test.bridge.reserve_client(creator);
            let prior = reload.then(|| {
                let id = queue_build(&mut test, run(&root));
                finish_manifest(&mut test, id);
                id
            });
            fs::write(root.join("source"), "built").unwrap();
            compiler(
                &root,
                &format!("touch entered\nwait_for_file release\n{COMPILE}"),
            );
            let events = FileEvents::new(&root);
            let id = if let Some(id) = prior {
                test.bridge.reload_plugin_with_id(id).unwrap();
                id
            } else {
                queue_build(&mut test, run(&root))
            };
            test.bridge.start_detached(creator);
            test.bridge.remove_client(creator);
            events.wait("compiler", || root.join("entered").exists());
            if join == "during the build" {
                test.bridge.add_client(client).unwrap();
            }

            // Whether the first instance is ready, and whether it may continue.
            let first = Watched::new((false, join != "during startup"));
            let barrier = first.clone();
            let _probe = source::observe(&root.join("plugin.kdl"), move |_, phase| {
                if matches!(phase, source::Phase::Ready(_)) {
                    barrier.lock().0 = true;
                    barrier.wait_until("release startup", rv::default_timeout(), |s| {
                        s.1.then_some(())
                    });
                }
            });
            fs::write(root.join("release"), "").unwrap();
            pump_build(&mut test, false);
            first.wait_until("first instance ready", rv::default_timeout(), |s| {
                s.0.then_some(())
            });
            if join == "during startup" {
                test.bridge.add_client(client).unwrap();
                first.lock().1 = true;
            }
            pump_build(&mut test, true);
            test.finish_reload(id);

            let owner = if join == "never" { creator } else { client };
            assert_eq!(test.bridge.all_plugin_ids(), [(id, owner)], "{case}");
            let (count, runtimes) = std::sync::mpsc::channel();
            test.bridge
                .plugin_executor
                .execute_for_plugin(id, move |_, _, _| {
                    count.send(crate::plugin_process::runtime_count()).unwrap();
                });
            assert_eq!(
                runtimes.recv_timeout(rv::default_timeout()).unwrap(),
                1,
                "{case}"
            );
        }
    }
}

/// The client that owns a plugin's instance can leave at the moment its load ends. The plugin
/// keeps running for the client that stays, also when the one instance is shared.
#[test]
fn manifest_build_owner_leaving_as_the_load_ends_leaves_the_plugin_to_others() {
    let owner = ClientId::new(1);
    let other = ClientId::new(2);
    for shared in [false, true] {
        for reload in [false, true] {
            let case = format!("shared {shared}, reload {reload}");
            let (_dir, root) = fixture("pane", "pane");
            let mut test = TestBridge::new();
            test.connect(&[owner, other]);
            let run = run(&root)
                .with_configuration(BTreeMap::from([("shared".into(), shared.to_string())]));
            let prior = reload.then(|| {
                let id = queue_build(&mut test, run.clone());
                finish_manifest(&mut test, id);
                id
            });
            // A build holds the load until `pump_build`, after the hook below is installed.
            fs::write(root.join("source"), "built").unwrap();
            compiler(&root, COMPILE);
            let id = if let Some(id) = prior {
                test.bridge.reload_plugin_with_id(id).unwrap();
                id
            } else {
                queue_build(&mut test, run)
            };

            // If the load lets go of the plugin map between deciding to retire an instance and
            // removing it, the owner leaves right there. Otherwise it leaves after the load.
            let (leave, leaving) = std::sync::mpsc::channel();
            let (left, gone) = std::sync::mpsc::channel();
            let executor = test.bridge.plugin_executor.clone();
            executor.execute_for_plugin(id, move |_, map, _| {
                lifecycle::BEFORE_RETIREMENT.set(Some(Box::new(move || {
                    let exposed = map.try_lock().is_ok();
                    if exposed {
                        leave.send(()).unwrap();
                        gone.recv_timeout(yinz_test_support::default_timeout())
                            .unwrap();
                    }
                })));
            });
            pump_build(&mut test, false);
            // Dropping an unused hook also ends the wait below.
            executor.execute_for_plugin(id, |_, _, _| lifecycle::BEFORE_RETIREMENT.set(None));
            let exposed = leaving.recv_timeout(rv::default_timeout());
            assert_ne!(
                exposed,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout),
                "{case}"
            );
            test.bridge.remove_client(owner);
            if exposed.is_ok() {
                left.send(()).unwrap();
            }
            test.finish_reload(id);

            assert_eq!(test.bridge.all_plugin_ids(), [(id, other)], "{case}");
            let (count, runtimes) = std::sync::mpsc::channel();
            executor.execute_for_plugin(id, move |_, _, _| {
                count.send(crate::plugin_process::runtime_count()).unwrap();
            });
            assert_eq!(
                runtimes.recv_timeout(rv::default_timeout()).unwrap(),
                1,
                "{case}"
            );
        }
    }
}

#[test]
fn manifest_build_late_peer_replay_on_launch_and_replacement() {
    for reload in [false, true] {
        let (_dir, root) = fixture("pipe", "pane\npermissions \"ReadApplicationState\"");
        let mut test = TestBridge::new();
        let prior = reload.then(|| start(&mut test, run(&root)));
        fs::write(root.join("source"), "staged").unwrap();
        compiler(&root, &COMPILE.replace("manifest-pane", "manifest-pipe"));
        let ready = Watched::new((0, 0));
        let barrier = ready.clone();
        let _probe = source::observe(&root.join("plugin.kdl"), move |_, phase| {
            if matches!(phase, source::Phase::Ready(_)) {
                barrier.lock().0 += 1;
                barrier.wait_until("release peer", rv::default_timeout(), |s| {
                    (s.1 >= s.0).then_some(())
                });
            }
        });
        let id = if let Some(id) = prior {
            test.bridge.reload_plugin_with_id(id).unwrap();
            id
        } else {
            test.connect(&[ClientId::new(1)]);
            queue_build(&mut test, run(&root))
        };
        pump_build(&mut test, false);
        ready.wait_until("primary ready", rv::default_timeout(), |s| {
            (s.0 == 1).then_some(())
        });
        joining_key(&mut test, id, 1, 'a');
        test.pipe(id, "before");
        // Join before the peer snapshot on both launch and replacement.
        test.bridge.add_client(ClientId::new(2)).unwrap();
        assert!(test.bridge.attaching.contains_key(&(id, ClientId::new(2))));
        joining_key(&mut test, id, 2, 'b');
        joining_pipe(&mut test, id, 2, "peer");
        ready.lock().1 = 1;
        ready.wait_until("second peer ready", rv::default_timeout(), |s| {
            (s.0 == 2).then_some(())
        });
        test.bridge.add_client(ClientId::new(3)).unwrap();
        joining_key(&mut test, id, 3, 'c');
        joining_pipe(&mut test, id, 3, "late");
        test.bridge.add_client(ClientId::new(4)).unwrap();
        joining_pipe(&mut test, id, 4, "cancelled");
        test.bridge.remove_client(ClientId::new(4));
        assert_eq!(test.pipe_failures(), ["cancelled"]);
        fs::write(root.join("source"), "fresh").unwrap();
        ready.lock().1 = 3;

        // Drive both loads in bus order. Draining the bus for acknowledgements
        // between them could discard the fresh attachment's ManifestPrepared.
        let bus = test.receiver::<PluginInstruction>();
        let deadline = Instant::now() + rv::default_timeout();
        let mut acknowledgements = vec![];
        for first in [true, false] {
            let mut applied = false;
            loop {
                match bus
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap()
                    .0
                {
                    PluginInstruction::ApplyCachedEvents {
                        load_id,
                        plugin_ids,
                        done_receiving_permissions,
                    } => {
                        assert_eq!(plugin_ids, [id]);
                        if first {
                            // The peer is installed, but replay has not started. Admit
                            // a real mailbox reply between its directed and broadcast pipes.
                            let client = ClientId::new(2);
                            let (peer, subscriptions) = test
                                .bridge
                                .plugin_map
                                .lock()
                                .unwrap()
                                .get_running_plugin_and_subscriptions(id, client)
                                .unwrap();
                            let generation = peer.lock().unwrap().generation().unwrap();
                            subscriptions.lock().unwrap().insert(EventType::Timer);
                            let timer =
                                Event::Timer(yinz_types::units::FractionalSeconds::new(1.0));
                            let PluginInstruction::PluginReply(_, _, _, event, reply) =
                                crate::test_env::notification(generation, client, timer)
                            else {
                                panic!("expected a tagged timer");
                            };
                            test.bridge
                                .plugin_replies(
                                    id,
                                    generation,
                                    vec![(client, event, Some(reply))],
                                    tokio::sync::mpsc::channel(1).0,
                                )
                                .unwrap();
                            test.pipe(id, "all");
                        }
                        test.bridge
                            .apply_cached_events_for_load(
                                load_id,
                                plugin_ids,
                                done_receiving_permissions,
                                tokio::sync::mpsc::channel(1).0,
                            )
                            .unwrap();
                        applied = true;
                    },
                    PluginInstruction::ManifestReleased(ticket) => {
                        assert!(applied);
                        test.bridge.manifest_released(ticket);
                        break;
                    },
                    PluginInstruction::ManifestPrepared(ticket) => {
                        test.bridge.manifest_prepared(ticket).unwrap()
                    },
                    PluginInstruction::PipeCompleted(completion) => {
                        for (name, result) in test.bridge.update_cli_pipe_state(vec![completion]) {
                            result.unwrap();
                            acknowledgements.push(name);
                        }
                    },
                    PluginInstruction::PluginFailed { error, .. } => panic!("{error}"),
                    _ => {},
                }
            }
            if first {
                assert!(test.bridge.pending_pipes.has_recipient(id));
                joining_key(&mut test, id, 3, 'd');
            }
        }
        test.settle(id);
        acknowledgements.extend(test.pipe_acknowledgements());
        acknowledgements.sort();
        assert_eq!(acknowledgements, ["all", "before", "late", "peer"]);
        assert!(!test.bridge.pending_pipes.has_recipient(id));
        assert!(test.bridge.attaching.is_empty());
        let frames = frames_by_client(&mut test, id);
        for (client, label) in [(1, "staged"), (2, "staged"), (3, "fresh")] {
            assert!(
                frames.contains(&(ClientId::new(client), format!("size {label} edited"))),
                "{frames:?}"
            );
        }
        let log = calls(&root);
        let delivered: Vec<_> = log
            .lines()
            .filter(|l| l.contains("Key") || l.contains("Timer") || *l == "pipe")
            .collect();
        // Each client receives the broadcast once. The late client's queue
        // spans both sides of the first release and preserves callback order.
        assert_eq!(delivered.len(), 12, "{log}");
        assert!(
            delivered.windows(3).any(|batch| batch[0].contains("\"b\"")
                && batch[1] == "pipe"
                && batch[2].contains("Timer")),
            "{log}"
        );
        assert!(
            delivered[8].contains("\"c\"")
                && delivered[9..11] == ["pipe", "pipe"]
                && delivered[11].contains("\"d\""),
            "{log}"
        );
        assert_eq!(
            fs::read_to_string(root.join("builds")).unwrap(),
            "built\nbuilt\n"
        );
    }
}

fn attachment_indications(test: &TestBridge, id: PluginId) -> Vec<(ClientId, String)> {
    let screen = test.receiver::<ScreenInstruction>();
    screen
        .try_iter()
        .filter_map(|(i, _)| match i {
            ScreenInstruction::StartClientPluginLoadingIndication(pid, client, stage)
                if pid == id =>
            {
                Some((client, stage.to_string()))
            },
            _ => None,
        })
        .collect()
}

#[test]
fn manifest_build_join_during_git_reload_selection() {
    for fail in [false, true] {
        let (mut test, root, _, _) = installed_build();
        let id = start(&mut test, git("tools/plugin.kdl"));
        pump_build(&mut test, true);
        let events = FileEvents::new(&root);
        let fail_once = if fail { "exit 42" } else { ":" };
        yinz_test_support::write_manifest_build(
            &root,
            &format!(
                "if [ ! -f entered ]; then touch entered; wait_for_file release; {fail_once}; fi"
            ),
        );
        test.bridge.reload_plugin_with_id(id).unwrap();
        // The harness processes Git completion only at the next pump.
        let joining = ClientId::new(2);
        let departing = ClientId::new(3);
        test.bridge.add_client(joining).unwrap();
        joining_key(&mut test, id, 2, 'b');
        test.bridge.add_client(departing).unwrap();
        joining_key(&mut test, id, 3, 'c');
        test.bridge.remove_client(departing);
        assert!(attachment_indications(&test, id).is_empty());

        pump_build(&mut test, false);
        events.wait("Git reload compiler", || root.join("entered").exists());
        assert_eq!(
            attachment_indications(&test, id),
            [(joining, format!("Building plugin_{id}"))]
        );
        joining_key(&mut test, id, 1, 'a');
        test.settle(id);
        assert!(
            frames_by_client(&mut test, id).contains(&(ClientId::new(1), "size git edited".into()))
        );
        assert_eq!(calls(&root).matches("Key").count(), 1);

        fs::write(root.join("release"), "").unwrap();
        pump_build(&mut test, true);
        if fail {
            assert!(test.bridge.builds.errors[&id].contains("42"));
            pump_build(&mut test, true); // Fresh attachment to the surviving plugin.
        }
        test.finish_reload(id);
        assert!(test.bridge.attaching.is_empty());
        assert!(frames_by_client(&mut test, id).contains(&(joining, "size git edited".into())));
        let log = calls(&root);
        let keys: Vec<_> = log.lines().filter(|line| line.contains("Key")).collect();
        assert_eq!(keys.len(), 2, "{log}");
        assert!(
            keys[0].contains("\"a\"") && keys[1].contains("\"b\""),
            "{log}"
        );
    }
}

#[test]
fn manifest_build_join_during_live_reload() {
    for fail in [false, true] {
        let (_dir, root) = fixture("pipe", "pane\npermissions \"ReadApplicationState\"");
        let mut test = TestBridge::new();
        let id = start(&mut test, run(&root));
        let events = FileEvents::new(&root);
        fs::write(root.join("source"), "fresh").unwrap();
        let fail_once = if fail { "exit 42" } else { ":" };
        compiler(
            &root,
            &format!(
            "if [ ! -f entered ]; then touch entered; wait_for_file release; {fail_once}; fi\n{}",
            COMPILE.replace("manifest-pane", "manifest-pipe")
        ),
        );
        test.bridge.reload_plugin_with_id(id).unwrap();
        events.wait("reload compiler", || root.join("entered").exists());
        test.bridge.add_client(ClientId::new(2)).unwrap();
        joining_key(&mut test, id, 2, 'b');
        joining_pipe(&mut test, id, 2, "joining");
        test.bridge.add_client(ClientId::new(3)).unwrap();
        joining_pipe(&mut test, id, 3, "departing");
        test.bridge.remove_client(ClientId::new(3));
        assert_eq!(test.pipe_failures(), ["departing"]);
        joining_key(&mut test, id, 1, 'a');
        test.settle(id);
        assert!(frames_by_client(&mut test, id)
            .contains(&(ClientId::new(1), "size one argument edited".into())));
        assert_eq!(calls(&root).matches("update ").count(), 1);
        fs::write(root.join("release"), "").unwrap();
        pump_build(&mut test, true);
        if fail {
            assert!(test.bridge.builds.errors[&id].contains("42"));
            pump_build(&mut test, true);
        }
        test.finish_reload(id);
        assert_eq!(test.pipe_acknowledgements(), ["joining"]);
        assert!(!test.bridge.pending_pipes.has_recipient(id));
        assert!(frames_by_client(&mut test, id)
            .contains(&(ClientId::new(2), "size fresh edited".into())));
        let log = calls(&root);
        let delivered: Vec<_> = log
            .lines()
            .filter(|l| l.starts_with("update ") && l.contains("Key") || *l == "pipe")
            .collect();
        assert_eq!(delivered.len(), 3, "{log}");
        assert!(
            delivered[0].contains("\"a\"")
                && delivered[1].contains("\"b\"")
                && delivered[2] == "pipe",
            "{log}"
        );
        assert_eq!(log.matches("init fresh").count(), if fail { 1 } else { 2 });
    }
}

#[test]
fn manifest_build_attachment_replays_only_joining_client_in_order() {
    let (_dir, root) = fixture("pipe", "pane\npermissions \"ReadApplicationState\"");
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    let events = FileEvents::new(&root);
    fs::write(root.join("source"), "joining").unwrap();
    compiler(
        &root,
        &format!(
            "if [ -f entered ]; then wait_for_file third; fi\ntouch entered\nwait_for_file release\n{}",
            COMPILE.replace("manifest-pane", "manifest-pipe")
        ),
    );
    test.bridge.add_client(ClientId::new(2)).unwrap();
    events.wait("attach started", || root.join("entered").exists());
    test.bridge.add_client(ClientId::new(3)).unwrap();
    assert_eq!(
        attachment_indications(&test, id),
        [
            (ClientId::new(2), format!("Building plugin_{id}")),
            (ClientId::new(3), format!("Building plugin_{id}")),
        ]
    );
    joining_key(&mut test, id, 1, 'a');
    joining_key(&mut test, id, 2, 'b');
    joining_pipe(&mut test, id, 2, "joining");
    joining_key(&mut test, id, 2, 'c');
    joining_key(&mut test, id, 3, 'd');
    joining_pipe(&mut test, id, 3, "deferred");
    test.settle(id);
    assert!(frames_by_client(&mut test, id)
        .contains(&(ClientId::new(1), "size one argument edited".into())));
    assert_eq!(calls(&root).matches("update ").count(), 1);
    fs::write(root.join("release"), "").unwrap();
    pump_build(&mut test, false);
    // Client 2 now owns the plugin-wide replay cache. A directed pipe
    // belongs only to 3, while a broadcast must reach each instance once.
    joining_pipe(&mut test, id, 3, "handoff");
    test.pipe(id, "all");
    pump_build(&mut test, true);
    test.finish_reload(id);
    assert_eq!(test.pipe_acknowledgements(), ["joining"]);
    assert!(test.bridge.pending_pipes.has_recipient(id));
    joining_key(&mut test, id, 3, 'e');
    fs::write(root.join("third"), "").unwrap();
    pump_build(&mut test, true);
    test.finish_reload(id);
    let mut acknowledged = test.pipe_acknowledgements();
    acknowledged.sort();
    assert_eq!(acknowledged, ["all", "deferred", "handoff"]);
    assert!(!test.bridge.pending_pipes.has_recipient(id));
    let frames = frames_by_client(&mut test, id);
    for client in [2, 3] {
        assert!(frames.contains(&(ClientId::new(client), "size joining edited".into())));
    }
    let log = calls(&root);
    let delivered: Vec<_> = log
        .lines()
        .filter(|l| l.starts_with("update ") || *l == "pipe")
        .collect();
    assert_eq!(delivered.len(), 11, "{log}");
    assert!(
        delivered[0].contains("\"a\"")
            && delivered[1].contains("\"b\"")
            && delivered[2] == "pipe"
            && delivered[3].contains("\"c\"")
            && delivered[4..6] == ["pipe", "pipe"]
            && delivered[6].contains("\"d\"")
            && delivered[7..10] == ["pipe", "pipe", "pipe"]
            && delivered[10].contains("\"e\""),
        "{log}"
    );
}

#[test]
fn manifest_build_deferred_attachment_failure_rejects_only_its_waiter() {
    let (_dir, root) = fixture("pane", "pane");
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    let original = test.instance_id(id, ClientId::new(1));
    fs::write(root.join("source"), "second").unwrap();
    compiler(
        &root,
        &format!("if [ -f builds ]; then exit 37; fi\n{COMPILE}"),
    );
    test.bridge.add_client(ClientId::new(2)).unwrap();
    // Join during the handoff, before the executor reservation is released.
    pump_build(&mut test, false);
    test.bridge.add_client(ClientId::new(3)).unwrap();
    joining_pipe(&mut test, id, 3, "deferred");
    assert!(test.bridge.attaching.contains_key(&(id, ClientId::new(3))));
    pump_build(&mut test, true);
    test.finish_reload(id);
    pump_build(&mut test, true);
    assert_eq!(test.pipe_failures(), ["deferred"]);
    assert!(!test.bridge.pending_pipes.has_recipient(id));
    assert!(test.bridge.attaching.is_empty());
    assert_eq!(test.instance_id(id, ClientId::new(1)), original);
    assert!(test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .contains(id, ClientId::new(2)));
    assert!(test.bridge.builds.errors[&id].contains("37"));
    let failures: Vec<_> = test
        .receiver::<ScreenInstruction>()
        .try_iter()
        .filter_map(|(i, _)| match i {
            ScreenInstruction::StartClientPluginLoadingIndication(pid, client, stage)
                if pid == id && stage.is_error() =>
            {
                Some((client, stage.to_string()))
            },
            _ => None,
        })
        .collect();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].0, ClientId::new(3));
    assert!(failures[0]
        .1
        .contains(&format!("yinz plugins reload plugin_{id}")));
}

#[test]
fn manifest_build_returning_client_failure_and_retry() {
    use yinz_types::cli::{PluginOperation as Op, PluginState};
    let (_dir, root) = fixture("pane", "pane");
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    test.bridge.remove_client(ClientId::new(1));
    test.settle(id);
    assert!(!test
        .bridge
        .plugin_map
        .lock()
        .unwrap()
        .has_available_instance(id));
    compiler(&root, "exit 37");
    test.bridge.add_client(ClientId::new(2)).unwrap();
    joining_pipe(&mut test, id, 2, "joining");
    pump_build(&mut test, true);
    assert_eq!(test.pipe_failures(), ["joining"]);
    let status = |test: &mut TestBridge| {
        test.bridge
            .plugin_request(
                lifecycle_request(Op::Inspect, &run(&root)),
                ClientId::new(2),
            )
            .unwrap()
            .plugins
            .remove(0)
    };
    let failed = status(&mut test);
    assert_eq!(failed.state, PluginState::Failed);
    let error = failed.latest_error.unwrap();
    assert!(
        error.contains("37") && error.contains(&root.display().to_string()),
        "{error}"
    );
    test.bridge.remove_client(ClientId::new(2));
    compiler(&root, "exit 41");
    test.bridge.add_client(ClientId::new(4)).unwrap();
    pump_build(&mut test, true);
    assert!(status(&mut test).latest_error.unwrap().contains("41"));
    test.bridge.remove_client(ClientId::new(4));
    fs::write(root.join("source"), "retry").unwrap();
    compiler(&root, COMPILE);
    test.bridge.add_client(ClientId::new(3)).unwrap();
    pump_build(&mut test, true);
    test.finish_reload(id);
    let running = status(&mut test);
    assert_eq!(running.state, PluginState::Running);
    assert!(running.latest_error.is_none());
    assert!(calls(&root).contains("init retry"));
}

#[test]
fn manifest_build_git_deferred_reload_preserves_late_peer_input() {
    let (mut test, root, _, _) = installed_build();
    let late = ClientId::new(3);
    test.connect(&[ClientId::new(1), ClientId::new(2)]);
    let ready = Watched::new((0, false));
    let barrier = ready.clone();
    let _probe = source::observe(&root.join("plugin.kdl"), move |_, phase| {
        if matches!(phase, source::Phase::Ready(_)) {
            barrier.lock().0 += 1;
            if barrier.get().0 == 2 {
                barrier.wait_until("release initial peer", rv::default_timeout(), |s| {
                    s.1.then_some(())
                });
            }
        }
    });

    let run = git("tools/plugin.kdl");
    let id = queue_build(&mut test, run.clone());
    let mut request = lifecycle_request(yinz_types::cli::PluginOperation::Reload, &run);
    request.target = Some(format!("plugin_{id}"));
    test.bridge
        .plugin_request(request, ClientId::new(1))
        .unwrap();
    assert!(test.bridge.pending_plugin_id_reloads.contains(&id));
    pump_build(&mut test, false); // Git selection
    pump_build(&mut test, false); // Initial build
    ready.wait_until("peer snapshot taken", rv::default_timeout(), |s| {
        (s.0 == 2).then_some(())
    });
    joining_key(&mut test, id, 1, 'a');
    test.bridge.add_client(late).unwrap();
    joining_key(&mut test, id, 3, 'c');
    ready.lock().1 = true;
    test.finish_reload(id);
    pump_build(&mut test, true); // Release starts the deferred reload.
    assert!(!test.bridge.pending_plugin_id_reloads.contains(&id));
    assert!(test.bridge.attaching.contains_key(&(id, late)));
    assert!(!calls(&root).contains("\"c\""));

    pump_build(&mut test, false); // Replacement Git selection
    joining_key(&mut test, id, 3, 'd');
    pump_build(&mut test, true);
    // The replacement's first broadcast is already in the late peer's FIFO.
    test.bridge
        .update_plugins(
            vec![(Some(id), None, Event::ConfigWasWrittenToDisk)],
            tokio::sync::mpsc::channel(1).0,
        )
        .unwrap();
    test.finish_reload(id);
    assert!(test.bridge.attaching.is_empty());
    let log = calls(&root);
    assert_eq!(log.matches("ConfigWasWrittenToDisk").count(), 3, "{log}");
    let keys: Vec<_> = log.lines().filter(|line| line.contains("Key")).collect();
    assert_eq!(keys.len(), 3, "{log}");
    for (line, key) in keys.iter().zip(["\"a\"", "\"c\"", "\"d\""]) {
        assert!(line.contains(key), "{log}");
    }
}

#[test]
fn manifest_build_git_deferred_reload_survives_success_and_failure() {
    use yinz_types::cli::PluginOperation;
    for (fail, by_id) in [(false, true), (true, true), (false, false), (true, false)] {
        let (mut test, root, _, _) = installed_build();
        let run = git("tools/plugin.kdl");
        let first = if fail {
            "if [ ! -f tried ]; then touch tried; exit 33; fi"
        } else {
            ""
        };
        yinz_test_support::write_warm_script(
            &root.join("make"),
            &format!("echo built >> builds\n{first}\npwd -P > entry.data"),
        );
        let client = ClientId::new(1);
        test.connect(&[client]);
        let id = queue_build(&mut test, run.clone());
        let mut request = lifecycle_request(PluginOperation::Reload, &run);
        request.target = Some(format!("plugin_{id}"));
        if by_id {
            test.bridge.plugin_request(request.clone(), client).unwrap();
        } else {
            test.bridge.reload_plugin(&run).unwrap();
        }
        let pending = |test: &TestBridge| {
            if by_id {
                test.bridge.pending_plugin_id_reloads.contains(&id)
            } else {
                test.bridge.pending_plugin_reloads.contains(&run)
            }
        };
        assert!(pending(&test));
        pump_build(&mut test, false);
        assert!(test
            .bridge
            .plugin_request(request, client)
            .unwrap_err()
            .to_string()
            .contains("build already in progress"));
        let bus = test.receiver::<PluginInstruction>();
        let deadline = Instant::now() + rv::default_timeout();
        let mut releases = 0;
        let mut failures = 0;
        while releases < 2 {
            match bus
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
                .0
            {
                PluginInstruction::ManifestPrepared(ticket) => {
                    test.bridge.manifest_prepared(ticket).unwrap()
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
                            tokio::sync::mpsc::channel(1).0,
                        )
                        .unwrap();
                },
                PluginInstruction::PluginFailed {
                    plugin_id,
                    load_id,
                    generation,
                    instance_id,
                    error,
                    failed_to_load,
                    ..
                } => {
                    assert!(fail && error.contains("33"), "{error}");
                    failures += 1;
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
                PluginInstruction::ManifestReleased(ticket) => {
                    if releases == 0 {
                        assert!(pending(&test));
                    }
                    test.bridge.manifest_released(ticket);
                    releases += 1;
                },
                _ => {},
            }
        }
        assert_eq!(failures, usize::from(fail));
        assert!(!pending(&test));
        assert_eq!(
            fs::read_to_string(root.join("builds")).unwrap(),
            "built\nbuilt\n"
        );
        assert_eq!(
            calls(&root).matches("init git").count(),
            if fail { 1 } else { 2 }
        );
    }
}

#[test]
fn manifest_build_log_hint_falls_back_to_quoted_absolute_path() {
    let path = PathBuf::from(format!(
        "/tmp/it's/{}plugin.kdl",
        format!("{}/", " ".repeat(240)).repeat(12)
    ));
    let target = Url::from_file_path(&path).unwrap();
    assert!(target.as_str().len() > 8192);
    let diagnostic =
        background_plugins::build_diagnostic(&path, target.as_str(), &"é".repeat(2000));
    assert!(diagnostic.len() <= 8192);
    let quoted = path.to_str().unwrap().replace('\'', "'\\''");
    assert!(diagnostic.contains(&format!("yinz plugins log '{quoted}'")));
}

#[test]
fn postcard_oversized_command_releases_queued_worker_job() {
    worker_completion(false, true)
}

#[test]
fn postcard_native_worker_completion() {
    worker_completion(false, false)
}

#[test]
fn postcard_v1_worker_completion() {
    worker_completion(true, false)
}

fn worker_completion(force_json: bool, oversized: bool) {
    use yinz_bus::background_jobs::BackgroundJob;
    if reexec_with_postcard(force_json) {
        return;
    }
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let sdk = std::env::var_os("YINZ_TEST_SDK_RUNNER").unwrap();
    yinz_test_support::link_executable(Path::new(&sdk), &root.join("peer"));
    write(
        &root,
        "sdk",
        "workers \"echo\"\npermissions \"RunCommands\"",
    );
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    let workers = registry(&test);
    let (child, queued, _) = workers.worker_state("echo");
    let jobs = test.receiver::<BackgroundJob>();
    let instructions = test.receiver::<PluginInstruction>();
    post(&workers, "echo", if oversized { "run" } else { "native" });
    post(&workers, "echo", "next");
    workers.barrier(child);
    assert!(queued.load(Ordering::Acquire) > 0);
    let (actor, context) = jobs
        .try_iter()
        .find_map(|(job, _)| match job {
            BackgroundJob::RunCommand(pid, actor, _, _, _, _, context, None, None, Some(g)) => {
                assert_eq!((pid, g), (id, child));
                Some((actor, context))
            },
            _ => None,
        })
        .expect("worker issued command");
    // A stale token must not release the active job. A local encoding
    // failure must also preserve busy and the grant for the genuine result.
    let stale = [(
        "yinz.sdk.request".into(),
        format!("yinz.sdk:{}:1", workers.parent_generation),
    )]
    .into();
    let mut pending = vec![(
        actor,
        Event::RunCommandResult(Some(0), vec![], vec![], stale),
        None,
    )];
    if !force_json {
        pending.push((
            actor,
            Event::RunCommandOutput {
                data: vec![0; yinz_types::compact_bytes::MAX_BYTES + 1],
                stderr: true,
                context: context.clone(),
            },
            None,
        ));
    }
    test.bridge
        .plugin_replies(id, child, pending, tokio::sync::mpsc::channel(1).0)
        .unwrap();
    test.settle(id);
    workers.barrier(child);
    assert!(queued.load(Ordering::Acquire) > 0);
    let size = if oversized {
        yinz_types::compact_bytes::MAX_BYTES
    } else {
        5 << 20
    };
    test.bridge
        .senders
        .send_plugin_event(
            id,
            actor,
            Some(child),
            Event::RunCommandResult(Some(-7), vec![255; size], vec![0, 128, 255], context),
        )
        .unwrap();
    let (event, claim) = instructions
        .try_iter()
        .find_map(|(i, _)| match i {
            PluginInstruction::PluginReply(pid, client, g, event, claim) => {
                assert_eq!((pid, client, g), (id, actor, child));
                Some((event, claim))
            },
            _ => None,
        })
        .unwrap();
    test.bridge
        .plugin_replies(
            id,
            child,
            vec![(actor, event, Some(claim))],
            tokio::sync::mpsc::channel(1).0,
        )
        .unwrap();
    test.settle(id);
    workers.barrier(child);
    assert!(claim.claim().is_none());
    assert_eq!(queued.load(Ordering::Acquire), 0);
    // Both posts and the sole completion precede the barriers. Neither job has a timer.
    let answers: Vec<_> = instructions
        .try_iter()
        .filter_map(|(i, _)| match i {
            PluginInstruction::PluginReply(pid, client, g, event, _) => {
                assert_eq!((pid, client, g), (id, actor, workers.parent_generation));
                Some(event)
            },
            _ => None,
        })
        .collect();
    assert_eq!(
        answers,
        [
            if oversized {
                Event::CustomMessage("failed".into(), "result exceeds Postcard limits".into())
            } else {
                Event::CustomMessage("received".into(), "native".into())
            },
            Event::CustomMessage("next".into(), "body".into()),
        ]
    );
    assert!(!jobs
        .try_iter()
        .any(|(job, _)| matches!(job, BackgroundJob::RunCommand(..))));
}

#[test]
fn manifest_worker_sdk_round_trip() {
    if !reexec_with_postcard(true) {
        check_sdk_round_trip(
            Path::new(&std::env::var_os("YINZ_TEST_SDK_RUNNER").unwrap()),
            false,
        );
    }
}

#[test]
fn postcard_mixed_release_manifest_worker_sdk_round_trip() {
    if !reexec_with_postcard(false) {
        check_sdk_round_trip(
            Path::new(&std::env::var_os("YINZ_TEST_SDK_RUNNER").unwrap()),
            true,
        );
    }
}

fn check_sdk_round_trip(runner: &Path, binary: bool) {
    let logs = description::capture();
    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::copy(runner, root.join("peer")).unwrap();
    write(
        &root,
        "sdk",
        "workers \"echo\"\npermissions \"ReadApplicationState\"",
    );
    let processes = Arc::new(Mutex::new(HashMap::new()));
    let observed = processes.clone();
    let _guard = source::observe(&root.join("plugin.kdl"), move |g, phase| {
        if let source::Phase::Ready(runtime) = phase {
            assert_eq!(
                runtime.codec(),
                if binary {
                    yinz_plugin_protocol::postcard::CAPABILITY
                } else {
                    "json/1"
                }
            );
            assert_eq!(
                runtime.selected_revisions(),
                if binary { sdk_revisions() } else { vec![] }
            );
            // The status probe holds a weak reference. Keep the process handle through join.
            observed
                .lock()
                .unwrap()
                .insert(g, (runtime.interruption_handle(), runtime.reaped_status()));
        }
    });
    let mut test = TestBridge::new();
    let id = start(&mut test, run(&root));
    let workers = registry(&test);
    let (child, queued, cancelled) = workers.worker_state("echo");
    assert_ne!(child, workers.parent_generation);
    assert!(processes.lock().unwrap()[&child].1().is_none());
    let instructions = test.receiver::<PluginInstruction>();
    update(&mut test, id);
    let client = ClientId::new(1);
    let screen = test.receiver::<ScreenInstruction>();
    let deadline = Instant::now() + rv::default_timeout();
    let next = || {
        instructions
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
            .0
    };
    // The parent adds TabUpdate immediately before posting the job. Forward
    // its complete registration just as the plugin thread does.
    loop {
        match next() {
            PluginInstruction::PluginSubscribedToEvents(
                pid,
                actor,
                _,
                Some(events),
                instance,
                ..,
            ) => {
                assert_eq!((pid, actor), (id, client));
                assert!(events.contains(&EventType::TabUpdate));
                assert!(events.contains(&EventType::CustomMessage));
                test.bridge
                    .forward_background_subscriptions(pid, actor, events, instance);
                break;
            },
            PluginInstruction::PluginFailed { error, .. } => panic!("{error}"),
            _ => {},
        }
    }
    let next_reply = || loop {
        match next() {
            PluginInstruction::PluginReply(pid, actor, generation, event, reply) => {
                assert_eq!((pid, actor), (id, client));
                break (generation, event, reply);
            },
            PluginInstruction::PluginSubscribedToEvents(..) => {
                panic!("worker changed subscriptions")
            },
            PluginInstruction::PluginFailed { error, .. } => panic!("{error}"),
            _ => {},
        }
    };
    let (generation, timer, claim) = next_reply();
    assert_eq!(generation, child);
    assert!(matches!(timer, Event::Timer(_)));
    workers.barrier(child);
    assert!(queued.load(Ordering::Acquire) > 0);
    test.bridge
        .plugin_replies(
            id,
            child,
            vec![(client, timer, Some(claim))],
            tokio::sync::mpsc::channel(1).0,
        )
        .unwrap();
    test.settle(id);
    workers.barrier(child);
    assert!(claim.claim().is_none());
    assert_eq!(queued.load(Ordering::Acquire), 0);
    let (generation, event, reply) = next_reply();
    // A release can follow the callback's post. The barrier above covers
    // the entire worker turn, including reconciliation.
    assert!(!instructions
        .try_iter()
        .any(|(i, _)| matches!(i, PluginInstruction::PluginSubscribedToEvents(..))));
    assert_eq!(generation, workers.parent_generation);
    assert_eq!(event, Event::CustomMessage("answer".into(), "tsur".into()));
    let marker = format!("SDK parent received tsur for client 1 generation {generation}");
    let received = || {
        logs.lock()
            .unwrap()
            .iter()
            .any(|line| line.contains(&marker))
    };
    assert!(!received());
    test.bridge
        .plugin_replies(
            id,
            generation,
            vec![(client, event, Some(reply))],
            tokio::sync::mpsc::channel(1).0,
        )
        .unwrap();
    test.settle(id);
    assert!(reply.claim().is_none());
    assert!(received());

    // Only send the follow-up to a registered screen recipient.
    let registration = screen
        .try_iter()
        .filter_map(|(i, _)| match i {
            ScreenInstruction::UpdateBackgroundPluginSubscriptions(pid, actor, events)
                if (pid, actor) == (id, client) =>
            {
                Some(events)
            },
            _ => None,
        })
        .last()
        .unwrap();
    assert!(registration.contains(&EventType::TabUpdate));
    test.bridge
        .update_plugins(
            vec![(Some(id), Some(client), Event::TabUpdate(vec![]))],
            tokio::sync::mpsc::channel(1).0,
        )
        .unwrap();
    test.settle(id);
    assert!(logs
        .lock()
        .unwrap()
        .iter()
        .any(|line| line.contains("SDK parent received tabs for client 1")));
    test.bridge.unload_plugin(id).unwrap();
    workers
        .joined
        .wait_until("SDK worker joined", rv::default_timeout(), |joined| {
            joined.contains(&child).then_some(())
        });
    assert!(cancelled.load(Ordering::Acquire));
    assert!(processes.lock().unwrap()[&child].1().is_some());
}
