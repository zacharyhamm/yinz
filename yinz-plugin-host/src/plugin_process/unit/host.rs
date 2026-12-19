use super::*;
use crate::plugin_map::{PluginMap, RunningPlugin};
use crate::steel::repl;
use crate::test_env::test_env;
use serde_json::json;
use std::collections::HashSet;
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_steel::manifest::{pane_declaration, PaneDeclaration};
use yinz_steel::worker::{SourceParams, WorkerRuntime as Runtime};
use yinz_types::data::{EventType, PermissionType, PipeSource};
use yinz_types::input::layout::RunPluginLocation;

#[path = "direct_replies.rs"]
mod direct_replies;

pub(crate) mod source_observation {
    use super::*;
    pub(crate) enum Phase<'a> {
        Ready(&'a mut Runtime),
        Evaluated(&'a mut Runtime),
        Released,
    }

    type Hook = Arc<dyn Fn(u64, Phase<'_>) + Send + Sync>;
    static HOOKS: std::sync::LazyLock<Mutex<HashMap<std::path::PathBuf, Hook>>> =
        std::sync::LazyLock::new(Mutex::default);

    pub(crate) struct Observation(std::path::PathBuf);
    impl Drop for Observation {
        fn drop(&mut self) {
            HOOKS.lock().unwrap().remove(&self.0);
        }
    }
    pub(crate) fn observe(
        path: &Path,
        hook: impl Fn(u64, Phase<'_>) + Send + Sync + 'static,
    ) -> Observation {
        HOOKS
            .lock()
            .unwrap()
            .insert(path.to_owned(), Arc::new(hook));
        Observation(path.to_owned())
    }
    pub(crate) fn report(path: &Path, generation: u64, phase: Phase<'_>) {
        let hook = HOOKS.lock().unwrap().get(path).cloned();
        if let Some(hook) = hook {
            hook(generation, phase);
        }
    }
}

fn plugin(source: &str) -> PluginProcess {
    PluginProcess::new(source, Path::new("test.scm"), env(), Arc::default()).unwrap()
}

fn historical_plugin(source: &str) -> PluginProcess {
    let mut env = env();
    env.steel_fixture = Some(std::env::var_os("YINZ_STEEL_HISTORY").unwrap().into());
    PluginProcess::new(source, Path::new("test.scm"), env, Arc::default()).unwrap()
}

fn env() -> PluginEnv {
    let mut env = test_env();
    env.plugin_config.path = "test.scm".into();
    env.plugin_config.location = RunPluginLocation::File("test.scm".into());
    env
}

#[test]
fn lifecycle_uses_shared_subscriptions_commands_and_replies() {
    let _owner = crate::reply_verifier::direct();
    let mut plugin = plugin(
        r#"
        (yinz-declare-pane)
        (define text "initial")
        (define (load configuration)
          (yinz-command (hash "Subscribe" (list "CustomMessage")))
          (set! text (string-append
            (hash-ref configuration "prefix")
            (number->string (hash-ref (yinz-command "GetPluginIds") "plugin_id")))))
        (define (update event)
          (set! text (car (hash-ref event "CustomMessage")))
          #t)
        (define (pipe message) (set! text (hash-ref message "payload")) #t)
        (define (render rows columns) text)
        (define (unload) (yinz-command (hash "Unsubscribe" (list "CustomMessage"))))
    "#,
    );
    plugin
        .load(&BTreeMap::from([("prefix".into(), "plugin-".into())]), true)
        .unwrap();
    assert_eq!(plugin.render(10, 80).unwrap(), b"plugin-1");
    assert!(plugin
        .env()
        .subscriptions
        .lock()
        .unwrap()
        .contains(&EventType::CustomMessage));
    assert!(plugin
        .update(&Event::CustomMessage("event".into(), "payload".into()))
        .unwrap());
    assert_eq!(plugin.render(10, 80).unwrap(), b"event");
    assert!(plugin
        .pipe(&PipeMessage::new(
            PipeSource::Keybind,
            "test",
            &Some("pipe\nframe".into()),
            &None,
            false
        ))
        .unwrap());
    assert_eq!(plugin.render(10, 80).unwrap(), b"pipe\n\rframe");
    let generation = plugin.generation();
    plugin.dispose_with_cleanup(true);
    assert!(!plugin
        .env()
        .subscriptions
        .lock()
        .unwrap()
        .contains(&EventType::CustomMessage));
    assert!(RUNTIMES.with(|runtimes| !runtimes.borrow().contains_key(&generation)));
}

#[test]
fn failed_and_interrupted_generations_cancel_preparations_before_replacement() {
    use crate::ClientId;
    use yinz_bus::server_instruction::ServerInstruction;
    use yinz_types::diagnostics::ErrorContext;
    use yinz_types::session_destination::*;

    for interrupted in [false, true] {
        let (server, requests) = channels::unbounded::<(ServerInstruction, ErrorContext)>();
        let server = SenderWithContext::new(server);
        let worker = std::thread::spawn(move || {
            let mut pending = std::collections::HashMap::new();
            let mut retired_id = None;
            for index in 0..6 {
                let ServerInstruction::SessionRequest {
                    client,
                    request,
                    reply,
                } = requests.recv_timeout(Duration::from_secs(10)).unwrap().0
                else {
                    panic!("expected session request")
                };
                assert!([ClientId::new(2), ClientId::new(3)].contains(&client));
                match request.request {
                    ClientRequest::Switch(SwitchRequest::Prepare { id, .. }) => {
                        if index == 4 {
                            assert_ne!(Some(&id), retired_id.as_ref());
                        } else {
                            assert!(index < 2);
                            retired_id = Some(id.clone());
                        }
                        assert!(pending.insert(client, id).is_none());
                        reply.send(Ok(ClientReply::Pending)).unwrap();
                    },
                    ClientRequest::Switch(SwitchRequest::Cancel(id)) => {
                        assert_eq!(pending.remove(&client), Some(id));
                        let _ = reply.send(Ok(ClientReply::Complete));
                    },
                    _ => panic!("unexpected session operation"),
                }
            }
            assert!(pending.is_empty());
            assert!(requests.try_recv().is_err());
        });
        let prepare = |plugin: &mut PluginProcess, client| {
            plugin.env_mut().client_id = client;
            crate::session_destinations::switch(
                plugin.env_mut(),
                SwitchRequest::Prepare {
                    id: "picker".into(),
                    target: SwitchTarget {
                        destination: Destination::Local,
                        name: "target".into(),
                        saved: false,
                    },
                },
            )
            .unwrap();
        };
        let mut old = plugin("(yinz-declare-pane) (define (render rows columns) \"old\")");
        old.env_mut().senders.to_server = Some(server.clone());
        prepare(&mut old, ClientId::new(2));
        prepare(&mut old, ClientId::new(3));
        old.env_mut().client_id = ClientId::new(4);
        old.env()
            .cancel_tripped
            .store(interrupted, Ordering::Release);
        old.dispose_with_cleanup(interrupted);
        old.dispose_with_cleanup(interrupted);
        assert!(old.env().session_preparations.is_empty());

        let mut replacement =
            plugin("(yinz-declare-pane) (define (render rows columns) \"replacement\")");
        replacement.env_mut().senders.to_server = Some(server);
        prepare(&mut replacement, ClientId::new(2));
        assert_eq!(replacement.env().session_preparations.len(), 1);
        replacement.dispose_with_cleanup(false);
        worker.join().unwrap();
    }
}

#[test]
fn denied_commands_are_errors_and_host_state_survives_them() {
    let mut plugin = plugin(
        r#"
        (yinz-declare-pane)
        (define (load configuration)
          (yinz-command (hash "RenameTabWithId" (list 1 "denied"))))
        (define (render rows columns) (yinz-command "GetYinzVersion"))
    "#,
    );
    let error = plugin.load(&BTreeMap::new(), true).unwrap_err();
    assert!(format!("{error:#}").contains("ChangeApplicationState"));
    assert!(!plugin.render(10, 80).unwrap().is_empty());
    plugin
        .env_mut()
        .permissions_requested
        .store(true, Ordering::Release);
    let error = plugin.load(&BTreeMap::new(), true).unwrap_err();
    assert!(format!("{error:#}").contains("PermissionRequestResult"));
    plugin
        .env_mut()
        .set_permissions([PermissionType::ChangeApplicationState].into());
    plugin.load(&BTreeMap::new(), true).unwrap();
}

#[test]
fn module_initialization_cannot_issue_host_commands() {
    let result = PluginProcess::new(
        "(yinz-command \"GetPluginIds\")",
        Path::new("test.scm"),
        env(),
        Arc::default(),
    );
    let error = match result {
        Ok(_) => panic!("module initialization acquired host authority"),
        Err(error) => error,
    };
    assert!(format!("{error:#}").contains("unavailable during module initialization"));
}

#[test]
fn replacement_and_disconnect_reject_old_generations() {
    let _owner = crate::reply_verifier::direct();
    let mut map = PluginMap::default();
    let first = plugin("(yinz-declare-pane) (define (render rows columns) \"old\")");
    let old = first.generation();
    let id = first.env().plugin_id;
    let client = first.env().client_id;
    let subscriptions = first.env().subscriptions.clone();
    let first = Arc::new(Mutex::new(RunningPlugin::new(first, 10, 80)));
    let previous = map.insert(id, client, first.clone(), subscriptions);
    assert!(previous.is_none());
    assert!(map.contains_generation(id, old));
    let second = plugin("(yinz-declare-pane) (define (render rows columns) \"new\")");
    let new = second.generation();
    let cancel = second.client_cancel();
    let subscriptions = second.env().subscriptions.clone();
    let previous = map.insert(
        id,
        client,
        Arc::new(Mutex::new(RunningPlugin::new(second, 10, 80))),
        subscriptions,
    );
    previous.unwrap().0.lock().unwrap().dispose();
    assert!(map.remove_matching_instance(id, &first).is_none());
    assert!(!map.contains_generation(id, old));
    assert!(map.contains_generation(id, new));
    assert!(RUNTIMES.with(|runtimes| !runtimes.borrow().contains_key(&old)));
    cancel.store(true, Ordering::Release);
    assert!(!map.contains_generation(id, new));
    assert_eq!(map.remove_disconnected_instances(id, &[]).len(), 1);
}

#[test]
fn cancellation_interrupts_guest_loops_and_skips_unload() {
    let mut env = env();
    let cancel = env.cancel.clone();
    let (sender, receiver) = channels::unbounded();
    env.senders.to_plugin = Some(SenderWithContext::new(sender));
    let mut plugin = PluginProcess::new(
        r#"
        (define (load configuration)
          (yinz-command (hash "Subscribe" (list "Key")))
          (let loop () (loop)))
        (define (unload) (yinz-command (hash "Subscribe" (list "CustomMessage"))))
    "#,
        Path::new("cancel.scm"),
        env,
        Arc::default(),
    )
    .unwrap();
    let canceller = thread::spawn(move || {
        let (instruction, _) = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(
            instruction,
            PluginInstruction::PluginSubscribedToEvents(..)
        ));
        cancel.store(true, Ordering::Release);
    });
    assert!(plugin.load(&BTreeMap::new(), true).is_err());
    canceller.join().unwrap();
    assert!(plugin.env().cancel_tripped.load(Ordering::Acquire));
    plugin.dispose_with_cleanup(true);
    assert!(!plugin
        .env()
        .subscriptions
        .lock()
        .unwrap()
        .contains(&EventType::CustomMessage));
}

#[test]
fn invalid_commands_are_rejected_before_dispatch() {
    let mut env = env();
    assert!(dispatch(&mut env, None, None, json!({"Subscribe": ["NotAnEvent"]})).is_err());
    assert!(env.subscriptions.lock().unwrap().is_empty());
}

#[test]
fn notification_history_waits_for_a_busy_screen() {
    let mut env = env();
    env.set_permissions(HashSet::from([PermissionType::ReadApplicationState]));
    let (sender, receiver) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(sender));
    let (finished, completion) = std::sync::mpsc::channel();
    let screen = thread::spawn(move || {
        let (instruction, _) = receiver
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        let yinz_bus::screen::ScreenInstruction::ListNotifications { response_channel } =
            instruction
        else {
            panic!("expected notification history request");
        };
        // Reattachment can exceed the old 100ms deadline; the query must keep waiting.
        assert!(matches!(
            completion.recv_timeout(Duration::from_millis(250)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        response_channel.send(vec![]).unwrap();
    });
    let result = dispatch(&mut env, None, None, json!("ListNotifications"));
    let _ = finished.send(());
    screen.join().unwrap();
    assert_eq!(result.unwrap(), json!([]));
}

#[test]
fn runtime_is_bound_to_its_executor_thread() {
    let plugin = plugin("(yinz-declare-pane) (define (render rows columns) \"frame\")");
    let mut plugin = thread::spawn(move || {
        let mut plugin = plugin;
        let error = plugin.render(10, 80).unwrap_err();
        assert!(format!("{error:#}").contains("pinned executor"));
        plugin
    })
    .join()
    .unwrap();
    assert_eq!(plugin.render(10, 80).unwrap(), b"frame");
}

#[test]
fn pane_declaration_is_read_from_the_evaluated_module_and_sealed() {
    let duplicate = BTreeMap::from([("duplicate_focused".to_owned(), "true".to_owned())]);
    assert!(!plugin("(define x 1)")
        .pane_declared(&BTreeMap::new())
        .unwrap());
    assert!(plugin("(yinz-declare-pane)")
        .pane_declared(&duplicate)
        .unwrap());
    let conditional = "(yinz-declare-pane-unless \"duplicate_focused\" \"true\")";
    assert!(plugin(conditional).pane_declared(&BTreeMap::new()).unwrap());
    assert!(!plugin(conditional).pane_declared(&duplicate).unwrap());

    let mut discovery = plugin("(set! yinz-worker-names (lambda () (yinz-declare-pane)))");
    assert!(!discovery.pane_declared(&BTreeMap::new()).unwrap());
    assert!(discovery
        .worker_names()
        .unwrap_err()
        .to_string()
        .contains("must be a top-level form"));

    let mut plugin = plugin("(define (load configuration) (yinz-declare-pane))");
    assert!(!plugin.pane_declared(&BTreeMap::new()).unwrap());
    let error = plugin.load(&BTreeMap::new(), true).unwrap_err();
    assert!(
        format!("{error:#}").contains("must be a top-level form"),
        "{error:#}"
    );
}

/// The pane each builtin declares; every other builtin runs headless.
fn expected_builtin_pane(name: &str) -> PaneDeclaration {
    match name {
        "compact-bar" | "tab-bar" | "status-bar" | "strider" | "configuration"
        | "multiple-select" | "agent-exit" | "quit-confirmation" | "shared-test" => {
            PaneDeclaration::Always
        },
        "new-agent" => PaneDeclaration::Unless {
            key: "duplicate_focused".into(),
            value: "true".into(),
        },
        "file-finder"
        | "agent-service"
        | "project-store"
        | "link"
        | "context-menu"
        | "agent-policy"
        | "agent-opencode"
        | "session-palette"
        | "layout-palette"
        | "plugin-palette"
        | "configuration-palette"
        | "repl"
        | "web" => PaneDeclaration::None,
        other => panic!("{other} has no expected pane declaration; add it to this table"),
    }
}

#[test]
fn migrated_builtins_load_through_the_real_host_dispatcher() {
    let plain = BTreeMap::new();
    let duplicate = BTreeMap::from([("duplicate_focused".to_owned(), "true".to_owned())]);
    // The web builtin publishes from the installed tree to the session's site.
    let data = tempfile::tempdir().unwrap();
    yinz_steel_builtins::install(&yinz_steel_builtins::asset_dir(), data.path()).unwrap();
    let site = yinz_types::web::SiteHandle::default();
    for &name in yinz_runtime::consts::BUILTIN_PLUGIN_NAMES {
        let builtin = yinz_runtime::builtins::lookup(name).unwrap();
        assert_eq!(
            crate::builtin_sdk::pane_declaration(builtin.pane),
            expected_builtin_pane(name),
            "{name}"
        );
        if builtin.destination == yinz_runtime::builtins::Destination::Sdk {
            // The per-tag installed integration test exercises the SDK process.
            let driver = data
                .path()
                .join("plugins/builtins")
                .join(format!("{name}.integration.test.scm"));
            assert!(
                driver.is_file() && !driver.is_symlink(),
                "missing SDK integration driver for {name}"
            );
            continue;
        }
        let source = yinz_steel_builtins::fixture_source(name).unwrap();
        let declaration = pane_declaration(&source)
            .unwrap_or_else(|error| panic!("{name} pane declaration: {error:#}"));
        assert_eq!(declaration, expected_builtin_pane(name), "{name}");
        let mut env = env();
        env.plugin_config = yinz_config::plugins::PluginConfig::from_run_plugin(
            &yinz_types::input::layout::RunPlugin {
                location: RunPluginLocation::Yinz(yinz_types::data::PluginTag::new(name)),
                ..Default::default()
            },
        )
        .unwrap();
        env.data_owner = yinz_runtime::plugin_location::location_url(&env.plugin_config.location);
        if name == "web" {
            env.web = crate::web_host::WebHost::new(Some(site.clone()));
            env.web.set_target(Some(env.plugin_id));
            env.yinz_data_dir = data.path().to_owned();
            env.resolved_source_path = Some(data.path().join("plugins/builtins/web.scm"));
        }
        let mut plugin = PluginProcess::new(
            &source,
            &yinz_steel_builtins::asset_dir().join(format!("{name}.scm")),
            env,
            Arc::default(),
        )
        .unwrap_or_else(|error| panic!("{name} initialization: {error:#}"));
        if name == "web" {
            // Named workers own this registration in production; a direct instance has none.
            let env = plugin.env();
            env.web.register(
                env.plugin_id,
                plugin.generation(),
                env.web_pending.clone(),
                env.unavailable.clone(),
            );
        }
        for configuration in [&plain, &duplicate] {
            assert_eq!(
                plugin
                    .pane_declared(configuration)
                    .unwrap_or_else(|error| panic!("{name} evaluated declaration: {error:#}")),
                declaration.applies(configuration),
                "{name} with {configuration:?}"
            );
        }
        plugin
            .load(&BTreeMap::new(), true)
            .unwrap_or_else(|error| panic!("{name} load: {error:#}"));
        plugin
            .render(20, 80)
            .unwrap_or_else(|error| panic!("{name} render: {error:#}"));
        if name == "web" {
            let published = site.current().expect("web builtin published its site");
            assert_eq!(published.pages.keys().collect::<Vec<_>>(), ["/", "/login"]);
            let assets = &published.assets["/static/"];
            for file in ["app.js", "login.js", "app.css", "manifest.webmanifest"] {
                assert!(assets.contains_key(file), "missing static {file}");
            }
        }
        plugin.dispose_with_cleanup(true);
    }
}

/// Test fixtures and examples are loaded as plugin entry files, so the host's static scan must
/// find their declarations. Libraries and the documented headless examples declare nothing.
#[test]
fn plugin_fixtures_and_examples_declare_their_panes_at_the_top_level() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let folders = [
        "yinz-plugin-host/src/unit/plugin_tests/fixtures",
        "yinz-steel-builtins/fixtures",
        "yinz-steel-builtins/assets/plugins/testing-fixtures",
        "example-plugins",
        "docs/examples",
    ];
    let mut checked = 0;
    for folder in folders {
        for entry in std::fs::read_dir(root.join(folder)).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.ends_with(".scm") || name.ends_with(".test.scm") {
                continue;
            }
            let expected = match name.as_str() {
                "fixture.scm"
                | "fixture_command.scm"
                | "fixture_layout_files.scm"
                | "fixture_runaway.scm"
                | "fixture_spawn_agent.scm"
                | "fixture_with_permissions.scm"
                | "fixture-plugin-for-tests.scm"
                | "clock.scm"
                | "capabilities.scm"
                | "forms.scm" => PaneDeclaration::Always,
                "data_helpers.scm"
                | "agent-provider.scm"
                | "notification-policy.scm"
                | "notification-history.scm"
                | "palette-table.scm"
                | "marker-project.scm"
                | "web-custom.scm"
                | "web-annotations.scm"
                | "web-sections.scm" => PaneDeclaration::None,
                other => panic!("{folder}/{other} has no expected pane declaration"),
            };
            let source = std::fs::read_to_string(&path).unwrap();
            let declaration = pane_declaration(&source)
                .unwrap_or_else(|error| panic!("{folder}/{name}: {error:#}"));
            assert_eq!(declaration, expected, "{folder}/{name}");
            checked += 1;
        }
    }
    assert_eq!(
        checked, 19,
        "every fixture and example entry file was classified"
    );
}

#[test]
fn callback_context_preserves_and_restores_the_acting_client() {
    let mut env = env();
    let numeric = crate::ClientId::new(9);
    let attached = crate::ClientId::for_attachment(
        9,
        yinz_types::render_negotiation::AttachmentGeneration([3; 16]),
    );
    let original = env.client_id;
    for (owner, requester) in [
        (original, numeric),
        (attached, numeric),
        (numeric, attached),
    ] {
        env.client_id = owner;
        if owner != original {
            env.issued_actors.insert(requester);
        }
        let mut call = |command| {
            let result = dispatch(&mut env, Some(actor_context(requester)), None, command);
            assert_eq!(env.client_id, owner);
            result
        };
        assert_eq!(call(json!("GetPluginIds")).unwrap()["client_id"], 9);
        assert!(call(json!({"Subscribe": ["invalid"]})).is_err());
        assert_eq!(
            call(json!({"RequestPluginPermissions": ["ReadFiles"]}))
                .unwrap_err()
                .to_string(),
            "missing Steel coordinator"
        );
        let error = call(json!({"FsRead":{"path":"/host/file","offset":null,"max_bytes":null}}))
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("request it with RequestPluginPermissions"),
            "{error:#}"
        );
    }
}

fn repl_env() -> PluginEnv {
    let mut env = env();
    env.plugin_config = yinz_config::plugins::PluginConfig::from_run_plugin(
        &yinz_types::input::layout::RunPlugin {
            location: RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("repl")),
            ..Default::default()
        },
    )
    .unwrap();
    env
}

type ReplReplies = channels::Receiver<(
    yinz_bus::ServerInstruction,
    yinz_types::diagnostics::ErrorContext,
)>;

fn session_repl(data: Option<&Path>) -> (PluginProcess, ReplReplies) {
    let mut env = repl_env();
    let (sender, receiver) = channels::unbounded();
    env.senders.to_server = Some(SenderWithContext::new(sender));
    let plugin = if let Some(data) = data {
        let selected =
            crate::steel::preparation::script_source(&env.plugin_config, None, data).unwrap();
        env.resolved_source_path = Some(selected.path.clone());
        PluginProcess::new(&selected.source, &selected.path, env, Arc::default()).unwrap()
    } else {
        PluginProcess::new(
            "",
            &yinz_steel_builtins::asset_dir().join("repl.scm"),
            env,
            Arc::default(),
        )
        .unwrap()
    };
    (plugin, receiver)
}

fn repl_eval(receiver: &ReplReplies, plugin: &mut PluginProcess, source: &str) -> Value {
    use yinz_bus::ServerInstruction;
    plugin
        .pipe(&PipeMessage::new(
            PipeSource::Cli("repl-test".into()),
            "__yinz_repl_eval",
            &Some(source.into()),
            &None,
            true,
        ))
        .unwrap();
    let (instruction, _) = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
    let ServerInstruction::CliPipeOutput(pipe, output) = instruction else {
        panic!("unexpected REPL response: {instruction:?}");
    };
    assert_eq!(pipe, "repl-test");
    serde_json::from_str::<Value>(&output).unwrap()
}

#[test]
fn session_repl_imports_from_retained_builtin_generation() {
    use std::fs;
    use yinz_runtime::builtin_generation::{builtin_path, pin_session_generation};

    let data = tempfile::tempdir().unwrap();
    let data = data.path().canonicalize().unwrap();
    let plugins = data.join("plugins");
    let tree = plugins.join("builtins");
    let install = |value| {
        fs::create_dir_all(&tree).unwrap();
        fs::write(tree.join("repl.scm"), format!("(define initial {value})")).unwrap();
        fs::write(
            tree.join("unseen.scm"),
            format!("(provide unseen) (define unseen {value})"),
        )
        .unwrap();
    };
    install(20);
    let old = pin_session_generation(&data).unwrap();
    let (mut running, running_replies) = session_repl(Some(&data));
    assert!(
        repl_eval(&running_replies, &mut running, "(define remembered 2)")
            .get("error")
            .is_none()
    );
    {
        let publisher = fs::File::open(&plugins).unwrap();
        publisher.try_lock().unwrap();
        let backup = plugins.join("backup");
        fs::rename(&tree, &backup).unwrap();
        install(100);
        fs::write(
            tree.join("replacement.scm"),
            "(provide replacement) (define replacement 1)",
        )
        .unwrap();
        fs::remove_dir_all(backup).unwrap();
    }
    let import = r#"(require "./unseen.scm") (+ initial unseen remembered)"#;
    let replacement = r#"(require "./replacement.scm") replacement"#;
    let resolve_replacement = r#"(yinz-plugin-resolve "./replacement.scm")"#;
    let identity =
        |path: &Path| json!([format!("\"{}\"", url::Url::from_file_path(path).unwrap())]);
    // The resolver holds its own source identity. Check it against the same
    // generation as imports, including a target only the replacement has.
    let check_retained = |replies: &ReplReplies, plugin: &mut PluginProcess, entry: &Path| {
        assert_eq!(
            repl_eval(replies, plugin, "(yinz-plugin-location)")["values"],
            identity(entry)
        );
        assert_eq!(
            repl_eval(replies, plugin, r#"(yinz-plugin-resolve "./unseen.scm")"#)["values"],
            identity(&entry.with_file_name("unseen.scm"))
        );
        assert!(repl_eval(replies, plugin, resolve_replacement)["error"]
            .as_str()
            .unwrap()
            .contains("pinned plugin target is unavailable"));
    };
    assert!(
        repl_eval(&running_replies, &mut running, replacement)["error"]
            .as_str()
            .unwrap()
            .contains("pinned module is unavailable")
    );
    assert_eq!(
        repl_eval(&running_replies, &mut running, import)["values"],
        json!(["42"])
    );
    check_retained(&running_replies, &mut running, &tree.join("repl.scm"));
    let retained = builtin_path(&data, "repl").unwrap().canonicalize().unwrap();
    assert_ne!(retained, tree.join("repl.scm"));
    let (mut late, late_replies) = session_repl(Some(&data));
    repl_eval(&late_replies, &mut late, "(define remembered 2)");
    assert_eq!(
        repl_eval(&late_replies, &mut late, import)["values"],
        json!(["42"])
    );
    check_retained(&late_replies, &mut late, &retained);
    assert!(repl_eval(&late_replies, &mut late, replacement)["error"].is_string());
    late.dispose_with_cleanup(true);
    running.dispose_with_cleanup(true);
    drop(old);

    let _new = pin_session_generation(&data).unwrap();
    let (mut fresh, fresh_replies) = session_repl(Some(&data));
    repl_eval(&fresh_replies, &mut fresh, "(define remembered 2)");
    assert_eq!(
        repl_eval(&fresh_replies, &mut fresh, import)["values"],
        json!(["202"])
    );
    assert_eq!(
        repl_eval(&fresh_replies, &mut fresh, resolve_replacement)["values"],
        identity(&tree.join("replacement.scm"))
    );
    assert_eq!(
        repl_eval(&fresh_replies, &mut fresh, replacement)["values"],
        json!(["1"])
    );
    fresh.dispose_with_cleanup(true);
}

#[test]
fn session_repl_keeps_definitions_and_rejects_non_cli_evaluation() {
    let (mut plugin, receiver) = session_repl(None);
    let evaluate = |plugin: &mut PluginProcess, source: &str| repl_eval(&receiver, plugin, source);
    assert!(evaluate(&mut plugin, "(define answer 40)")
        .get("error")
        .is_none());
    assert_eq!(
        evaluate(&mut plugin, "(+ answer 2)")["values"],
        json!(["42"])
    );
    plugin
        .pipe(&PipeMessage::new(
            PipeSource::Plugin(yinz_types::internal_ids::PluginId::new(9)),
            "__yinz_repl_eval",
            &Some("(define forbidden 99)".into()),
            &None,
            true,
        ))
        .unwrap();
    assert!(receiver.try_recv().is_err());
    assert!(evaluate(&mut plugin, "forbidden")["error"].is_string());
    assert_eq!(
        evaluate(&mut plugin, "(+ answer 3)")["values"],
        json!(["43"])
    );
    assert!(plugin
        .env()
        .input_pipes_to_unblock
        .lock()
        .unwrap()
        .contains("repl-test"));
}

#[test]
fn unload_drains_replies_already_queued_for_its_generation() {
    use yinz_bus::background_jobs::BackgroundJob;
    use yinz_bus::screen::ScreenInstruction;
    let (jobs, requests) = channels::unbounded();
    let (notifications, queued) = channels::unbounded();
    let (screen, observed) = channels::unbounded();
    let mut env = env();
    env.set_permissions([PermissionType::RunCommands].into());
    env.senders.to_background_jobs = Some(SenderWithContext::new(jobs));
    env.senders.to_plugin = Some(SenderWithContext::new(notifications));
    env.senders.to_screen = Some(SenderWithContext::new(screen));
    let senders = env.senders.clone();
    let mut plugin = PluginProcess::new(
        r#"
      (define pending #f)
      (define (load config)
        (set! pending (yinz-run-command (hash "command" (list "/usr/bin/true")))))
      (define (unload)
        (yinz-then pending
          (lambda (reply)
            (unless (= (hash-ref reply "exit-code") 0) (error "command failed"))
            (yinz-command (hash "SetSelectable" #f)))))
    "#,
        Path::new("cleanup.scm"),
        env,
        Arc::default(),
    )
    .unwrap();
    plugin.load(&BTreeMap::new(), true).unwrap();
    let (id, client, generation, context) = loop {
        if let BackgroundJob::RunCommand(id, client, _, _, _, _, context, _, _, generation) =
            requests.recv_timeout(Duration::from_secs(10)).unwrap().0
        {
            break (id, client, generation.unwrap(), context);
        }
    };
    senders
        .send_plugin_event(
            id,
            client,
            Some(generation),
            Event::RunCommandResult(Some(0), vec![], vec![], context),
        )
        .unwrap();
    let reply = loop {
        if let PluginInstruction::PluginReply(_, _, _, Event::RunCommandResult(..), reply) =
            queued.recv_timeout(Duration::from_secs(10)).unwrap().0
        {
            break reply;
        }
    };
    plugin.dispose_with_cleanup(true);
    assert!(observed
        .try_iter()
        .any(|(instruction, _)| matches!(instruction, ScreenInstruction::SetSelectable(_, false))));
    assert!(reply.claim().is_none());
}

#[test]
fn unload_mailbox_drains_replies_under_their_original_attachments() {
    use yinz_bus::background_jobs::BackgroundJob;
    use yinz_types::render_negotiation::AttachmentGeneration;
    let old = crate::ClientId::for_attachment(2, AttachmentGeneration([1; 16]));
    let replacement = crate::ClientId::for_attachment(2, AttachmentGeneration([2; 16]));
    let (jobs, requests) = channels::unbounded();
    let (notifications, _queued) = channels::unbounded();
    let (screen, observed) = channels::unbounded();
    let mut env = env();
    env.client_id = old;
    env.senders.to_screen = Some(SenderWithContext::new(screen));
    env.set_permissions([PermissionType::RunCommands].into());
    env.senders.to_background_jobs = Some(SenderWithContext::new(jobs));
    env.senders.to_plugin = Some(SenderWithContext::new(notifications));
    let senders = env.senders.clone();
    senders.session.register_attachment(old);
    let mut plugin = PluginProcess::new(
        r#"
        (define finished (yinz-deferred))
        (define count 0)
        (define (update event)
          (when (hash-contains? event "CustomMessage")
            (yinz-then (yinz-run-command (hash "command" (list "/usr/bin/true")))
              (lambda (reply)
                (define stdout (hash-ref reply "stdout"))
                (define stderr (hash-ref reply "stderr"))
                (unless (and (bytevector? stdout) (bytevector? stderr)
                             (equal? (bytes->list stdout) (if (= count 0) '(0 128 255) '(254 3)))
                             (equal? (bytes->list stderr) (if (= count 0) '(129 1) '(7 240 0))))
                  (error "wrong unload reply bytes"))
                (yinz-command (hash "ShowCursor" (list 2 3)))
                (set! count (+ count 1))
                (when (= count 2) (yinz-resolve! finished #t))))) #f)
        (define (unload) finished)
    "#,
        Path::new("cleanup.scm"),
        env,
        Arc::default(),
    )
    .unwrap();
    plugin.load(&BTreeMap::new(), true).unwrap();
    for (client, stdout, stderr) in [
        (old, vec![0, 128, 255], vec![129, 1]),
        (replacement, vec![254, 3], vec![7, 240, 0]),
    ] {
        senders.session.register_attachment(client);
        plugin.env_mut().client_id = client;
        plugin
            .update(&Event::CustomMessage("start".into(), String::new()))
            .unwrap();
        let (id, generation, context) = loop {
            if let BackgroundJob::RunCommand(
                id,
                actor,
                _,
                _,
                _,
                _,
                context,
                _,
                _,
                Some(generation),
            ) = requests.recv_timeout(Duration::from_secs(10)).unwrap().0
            {
                assert_eq!(actor, client);
                break (id, generation, context);
            }
        };
        senders
            .send_plugin_event(
                id,
                client,
                Some(generation),
                Event::RunCommandResult(Some(0), stdout, stderr, context),
            )
            .unwrap();
    }
    plugin.dispose_with_cleanup(true);
    let completed: Vec<_> = observed
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            yinz_bus::screen::ScreenInstruction::ShowPluginCursor(_, actor, Some((2, 3))) => {
                Some(actor)
            },
            _ => None,
        })
        .collect();
    assert_eq!(completed, [old, replacement]);
}

#[test]
fn unload_deadline_bounds_both_pending_deferreds_and_guest_loops() {
    for body in ["(yinz-deferred)", "(let loop () (loop))"] {
        let mut plugin = plugin(&format!("(define (unload) {body})"));
        let started = std::time::Instant::now();
        let generation = plugin.generation();
        plugin.dispose_with_cleanup(true);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "unload was not bounded"
        );
        assert!(RUNTIMES.with(|runtimes| !runtimes.borrow().contains_key(&generation)));
    }
}

#[test]
fn steel_diagnostics_are_drained_without_becoming_rendered_content() {
    let mut plugin = historical_plugin(
        r#"
        (yinz-declare-pane)
        (yinz-log "initialization diagnostic")
        (define (load config) (yinz-log "load diagnostic"))
        (define (render rows columns)
          (yinz-log "render diagnostic")
          (display "visible frame"))
        "#,
    );
    plugin.load(&BTreeMap::new(), true).unwrap();
    assert_eq!(plugin.render(10, 80).unwrap(), b"visible frame");
    assert!(plugin
        .with_runtime(false, |runtime| {
            let outcome = runtime.worker.steel()?.value("%async-loaded")?;
            outcome.result?;
            Ok(outcome.logs)
        })
        .unwrap()
        .is_empty());
    plugin.dispose_with_cleanup(true);
}

#[test]
fn steel_load_schedules_its_initial_render_while_permissions_are_unanswered() {
    let (sender, receiver) = channels::unbounded();
    let mut env = env();
    env.senders.to_plugin = Some(SenderWithContext::new(sender));
    let mut plugin = PluginProcess::new(
        r#"
        (yinz-declare-pane)
        (define (load config)
          (yinz-command (hash "RequestPluginPermissions" '("PluginData")))
          (yinz-request-render))
        (define (render rows columns) "waiting for permission")
        "#,
        Path::new("test.scm"),
        env,
        Arc::default(),
    )
    .unwrap();
    plugin.load(&BTreeMap::new(), true).unwrap();
    assert_eq!(receiver.try_iter().filter(|(instruction, _)| matches!(instruction,
        PluginInstruction::PluginTick(id, client, generation)
            if *id == plugin.env().plugin_id && *client == plugin.env().client_id && *generation == plugin.generation()
    )).count(), 1);
    assert!(plugin.tick().unwrap());
    assert!(!plugin.tick().unwrap());
    assert_eq!(plugin.render(2, 40).unwrap(), b"waiting for permission");
    plugin.dispose_with_cleanup(true);
}

#[test]
fn cell_pixel_size_dispatch_uses_acting_client_without_permissions() {
    use yinz_bus::screen::ScreenInstruction;
    use yinz_types::pane_size::SizeInPixels;

    let mut env = env();
    let owner = env.client_id;
    let (sender, receiver) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(sender));
    let responder = std::thread::spawn(move || {
        for size in [
            Some(SizeInPixels {
                width: 9,
                height: 18,
            }),
            None,
        ] {
            let (instruction, _) = receiver.recv_timeout(Duration::from_secs(10)).unwrap();
            let ScreenInstruction::GetCellPixelSize {
                client_id,
                response_channel,
            } = instruction
            else {
                panic!("unexpected instruction: {instruction:?}");
            };
            assert_eq!(client_id, yinz_types::internal_ids::ClientId::new(9));
            response_channel.send(size).unwrap();
        }
    });
    for expected in [json!({"width": 9, "height": 18}), Value::Null] {
        let result = dispatch(
            &mut env,
            Some(actor_context(crate::ClientId::new(9))),
            None,
            json!("GetCellPixelSize"),
        )
        .unwrap();
        assert_eq!(result, expected);
        assert_eq!(env.client_id, owner);
    }
    responder.join().unwrap();
}

#[test]
fn restart_agent_pane_requires_run_commands_and_returns_the_screen_reply() {
    let mut env = env();
    env.steel_fixture = Some(std::env::var_os("YINZ_STEEL_HISTORY").unwrap().into());
    let (to_screen, screen) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(to_screen));
    let mut plugin = PluginProcess::new(
        r#"(yinz-declare-pane) (define result #f) (define failure #f)
        (define (load config)
          (yinz-catch (yinz-then (yinz-agent-restart 7 (hash "session" "resume" "prompt" "P" "context" (hash "job" "fix")))
            (lambda (reply) (set! result reply))) (lambda (error) (set! failure error))))
        (define (render rows columns) (yinz-json-string result))"#,
        Path::new("test.scm"), env, Arc::default(),
    ).unwrap();
    // The helper returns a rejected deferred when dispatch is denied.
    plugin.load(&BTreeMap::new(), true).unwrap();
    assert!(screen.try_recv().is_err());
    assert!(plugin
        .with_runtime(false, |runtime| runtime.value("failure"))
        .unwrap()
        .as_str()
        .unwrap()
        .contains("RunCommands"));
    plugin
        .env_mut()
        .set_permissions([PermissionType::RunCommands].into());
    let handler = std::thread::spawn(move || {
        let (
            yinz_bus::screen::ScreenInstruction::RestartAgentPane {
                pane_id,
                prompt,
                session,
                originating_plugin,
                response,
            },
            _,
        ) = screen.recv().unwrap()
        else {
            panic!("expected restart")
        };
        assert_eq!(pane_id.to_string(), "terminal_7");
        assert_eq!(prompt.as_deref(), Some("P"));
        assert_eq!(
            session,
            yinz_types::agent::control::AgentRestartSession::Resume
        );
        assert_eq!(originating_plugin.context["job"], "fix");
        response
            .send(Ok(yinz_types::agent::control::RestartedAgent {
                pane_id,
                session_id: Some("sid".into()),
                command: vec!["claude".into(), "P".into()],
            }))
            .unwrap();
    });
    plugin.load(&BTreeMap::new(), true).unwrap();
    handler.join().unwrap();
    let result: serde_json::Value =
        serde_json::from_slice(&plugin.render(10, 80).unwrap()).unwrap();
    assert_eq!(result["pane_id"], json!({"Terminal":7}));
    assert_eq!(result["session_id"], "sid");
    assert_eq!(result["command"], json!(["claude", "P"]));
}

#[test]
fn plugin_pane_in_place_of_pane_id_requires_open_terminals_or_plugins_and_reports_refusals() {
    let mut env = env();
    let (to_screen, screen) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(to_screen));
    let mut plugin = PluginProcess::new(
        r#"(yinz-declare-pane) (define result #f) (define failure #f)
        (define (open)
          (set! result #f) (set! failure #f)
          (yinz-catch (yinz-then (yinz-open-plugin-in-place-of 7 "file:/hook.scm"
              (hash "configuration" (hash "job" "42")))
            (lambda (reply) (set! result reply))) (lambda (error) (set! failure error))))
        (define (load config) (yinz-command (hash "Subscribe" (list "CustomMessage"))) (open))
        (define (update event) (open) #t)
        (define (render rows columns) (yinz-json-string (list result failure)))"#,
        Path::new("test.scm"),
        env,
        Arc::default(),
    )
    .unwrap();
    let outcome = |plugin: &mut PluginProcess| -> serde_json::Value {
        serde_json::from_slice(&plugin.render(10, 80).unwrap()).unwrap()
    };
    // Covering a pane is opening one: denied before anything reaches the screen.
    plugin.load(&BTreeMap::new(), true).unwrap();
    assert!(screen.try_recv().is_err());
    assert!(outcome(&mut plugin)[1]
        .as_str()
        .unwrap()
        .contains("OpenTerminalsOrPlugins"));
    plugin
        .env_mut()
        .set_permissions([PermissionType::OpenTerminalsOrPlugins].into());
    let handler = std::thread::spawn(move || {
        for refusal in [None, Some("pane terminal_7 is suppressed")] {
            let (
                yinz_bus::screen::ScreenInstruction::OpenPluginPaneInPlaceOfPaneId {
                    pane_id,
                    plugin_url,
                    configuration,
                    mut completion,
                    ..
                },
                _,
            ) = screen.recv().unwrap()
            else {
                panic!("expected an in-place plugin pane")
            };
            assert_eq!(pane_id.to_string(), "terminal_7");
            assert_eq!(plugin_url, "file:/hook.scm");
            assert_eq!(configuration["job"], "42");
            match refusal {
                None => completion.set_affected_pane_id(yinz_bus::PaneId::Plugin(
                    yinz_types::internal_ids::PluginId::new(12),
                )),
                Some(error) => {
                    completion.set_exit_status(1);
                    completion.set_error_message(error.into());
                },
            }
        }
    });
    let event = Event::CustomMessage("open".into(), String::new());
    plugin.update(&event).unwrap();
    assert_eq!(outcome(&mut plugin), json!([{"Plugin":12}, false]));
    plugin.update(&event).unwrap();
    let refused = outcome(&mut plugin);
    assert_eq!(refused[0], false);
    assert!(refused[1].as_str().unwrap().contains("is suppressed"));
    handler.join().unwrap();
}

#[test]
fn client_timezone_real_dispatch_selects_actor_and_preserves_server_local_offset() {
    const CHILD: &str = "YINZ_CLIENT_TIMEZONE_DISPATCH_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "plugin_process::tests::client_timezone_real_dispatch_selects_actor_and_preserves_server_local_offset", "--nocapture"])
            .env(CHILD, "1").env("TZ", "UTC").output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("timezone-dispatch-verified"));
        return;
    }

    use chrono::{Local, Offset, TimeZone};
    use yinz_bus::screen::ScreenInstruction;
    let mut env = env();
    let owner = env.client_id;
    let (sender, receiver) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(sender));
    let responder = std::thread::spawn(move || {
        while let Ok((instruction, _)) = receiver.recv() {
            let ScreenInstruction::GetClientTimezone {
                client_id,
                response_channel,
            } = instruction
            else {
                panic!("{instruction:?}")
            };
            let report = match client_id.get() {
                9 => Some("America/Chicago"),
                10 => Some("Asia/Kolkata"),
                _ => None,
            };
            response_channel
                .send(yinz_runtime::client_time::ClientTimeZone::from_client(
                    report,
                ))
                .unwrap();
        }
    });
    let mut call = |command: Value| {
        dispatch(
            &mut env,
            Some(actor_context(crate::ClientId::new(9))),
            None,
            command,
        )
    };
    assert_eq!(
        call(json!({"GetClientTimezone":{}})).unwrap(),
        "America/Chicago"
    );
    assert_eq!(
        call(json!({"GetClientTimezone":{"client_id":10}})).unwrap(),
        "Asia/Kolkata"
    );
    assert_eq!(
        call(json!({"GetClientTimezone":{"client_id":11}})).unwrap(),
        Value::Null
    );
    for (epoch, chicago) in [(1767225600000i64, -21600), (1782864000000, -18000)] {
        assert_eq!(
            call(json!({"GetLocalUtcOffset":{"epoch_ms":epoch,"client_id":9}})).unwrap(),
            chicago
        );
        assert_eq!(
            call(json!({"GetLocalUtcOffset":{"epoch_ms":epoch,"timezone":"Asia/Kolkata"}}))
                .unwrap(),
            19800
        );
        let local = Local
            .timestamp_millis_opt(epoch)
            .single()
            .unwrap()
            .offset()
            .fix()
            .local_minus_utc();
        assert_eq!(
            call(json!({"GetLocalUtcOffset":{"epoch_ms":epoch}})).unwrap(),
            local
        );
    }
    for payload in [
        json!({"epoch_ms":0,"client_id":11}),
        json!({"epoch_ms":0,"timezone":"invalid/zone"}),
        json!({"epoch_ms":i64::MAX,"client_id":9}),
    ] {
        assert_eq!(
            call(json!({"GetLocalUtcOffset":payload})).unwrap(),
            Value::Null
        );
    }
    assert!(format!(
        "{:#}",
        call(json!({"GetLocalUtcOffset":{"epoch_ms":0,"client_id":9,"timezone":"UTC"}}))
            .unwrap_err()
    )
    .contains("mutually exclusive"));
    let local_now = Local::now().offset().fix().local_minus_utc();
    assert_eq!(
        call(json!({"GetLocalUtcOffset":{"epoch_ms":i64::MAX}})).unwrap(),
        local_now
    );
    assert_eq!(env.client_id, owner);
    drop(env);
    responder.join().unwrap();
    println!("timezone-dispatch-verified");
}

#[test]
fn web_sdk_startup_phase_timings() {
    struct Capture(std::sync::Mutex<Vec<String>>);
    impl log::Log for Capture {
        fn enabled(&self, _: &log::Metadata<'_>) -> bool {
            true
        }
        fn log(&self, record: &log::Record<'_>) {
            let message = record.args().to_string();
            if message.starts_with("startup:") {
                self.0.lock().unwrap().push(message);
            }
        }
        fn flush(&self) {}
    }
    static CAPTURE: Capture = Capture(std::sync::Mutex::new(Vec::new()));
    log::set_logger(&CAPTURE).unwrap();
    log::set_max_level(log::LevelFilter::Info);
    for sample in 0..12 {
        CAPTURE.0.lock().unwrap().clear();
        let mut instance = plugin("(yinz-declare-pane) (define (load config) (void)) (define (render rows columns) \"ready\")");
        instance.load(&BTreeMap::new(), true).unwrap();
        assert_eq!(instance.render(10, 80).unwrap(), b"ready");
        let records = CAPTURE.0.lock().unwrap().clone();
        for phase in ["worker_ready", "module_eval", "load", "first_render"] {
            assert_eq!(
                records
                    .iter()
                    .filter(|line| line.contains(&format!("phase={phase} ")))
                    .count(),
                1
            );
        }
        if sample >= 2 {
            for record in records {
                println!("sample={} {record}", sample - 2);
            }
        }
        instance.dispose_with_cleanup(true);
    }
}

#[test]
fn granted_cwd_queries_preserve_distinct_guest_path_projections() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use yinz_bus::pty::PtyInstruction;
    use yinz_types::data::GetPaneCwdResponse;
    let mut env = env();
    env.plugin_id = yinz_types::internal_ids::PluginId::new(u32::MAX);
    env.client_id = u32::MAX.into();
    *env.permissions.lock().unwrap() = Some(HashSet::from([PermissionType::ReadApplicationState]));
    for (bytes, cwd, initial) in [
        ("/work/雪".as_bytes(), "/work/雪", "/work/雪"),
        (&b"/work/\xff"[..], "", "/work/�"),
    ] {
        let path = std::path::PathBuf::from(OsString::from_vec(bytes.to_vec()));
        env.plugin_cwd = path.clone();
        let (sender, receiver) = channels::unbounded();
        env.senders.to_pty = Some(SenderWithContext::new(sender));
        let responder = std::thread::spawn(move || {
            for reply in [
                GetPaneCwdResponse::Ok(path),
                GetPaneCwdResponse::Err("gone".into()),
            ] {
                let (
                    PtyInstruction::GetPaneCwd {
                        response_channel, ..
                    },
                    _,
                ) = receiver.recv().unwrap()
                else {
                    panic!("expected cwd query")
                };
                response_channel.send(reply).unwrap();
            }
        });
        let query = json!({"GetPaneCwd":{"pane_id":{"Terminal":1}}});
        assert_eq!(dispatch(&mut env, None, None, query.clone()).unwrap(), cwd);
        assert_eq!(
            dispatch(&mut env, None, None, query)
                .unwrap_err()
                .to_string(),
            "gone"
        );
        assert_eq!(
            dispatch(&mut env, None, None, json!("GetPluginIds")).unwrap(),
            json!({
                "initial_cwd": initial, "plugin_id":u32::MAX, "client_id":u32::MAX, "yinz_pid":std::process::id(),
                "host_id":yinz_types::internal_ids::HostId::new("test-host"), "hostname":yinz_runtime::host_identity::host_display_name(),
                "max_session_name_bytes": yinz_runtime::consts::YINZ_SOCK_MAX_LENGTH.saturating_sub(crate::test_env::test_paths().socket_dir().to_path_buf().join("x").as_os_str().len())
            })
        );
        responder.join().unwrap();
    }
}

/// One synchronous host command per `CustomMessage`, recording its value or error message.
fn command_outcome_plugin(command: &str, permission: PermissionType) -> PluginProcess {
    let mut env = env();
    env.set_permissions([permission].into());
    let source = format!(
        r#"(yinz-declare-pane) (define outcome #f)
        (define (load config) (yinz-command (hash "Subscribe" (list "CustomMessage"))))
        (define (update event)
          (set! outcome (with-handler (lambda (failure) (list "error" (error-object-message failure)))
            {command}))
          #t)
        (define (render rows columns) (yinz-json-string outcome))"#
    );
    let mut plugin =
        PluginProcess::new(&source, Path::new("test.scm"), env, Arc::default()).unwrap();
    plugin.load(&BTreeMap::new(), true).unwrap();
    plugin
}

fn next_command_outcome(plugin: &mut PluginProcess) -> serde_json::Value {
    plugin
        .update(&Event::CustomMessage("run".into(), String::new()))
        .unwrap();
    serde_json::from_slice(&plugin.render(10, 80).unwrap()).unwrap()
}

fn error_outcome(outcome: &serde_json::Value) -> &str {
    assert_eq!(outcome[0], "error", "{outcome}");
    outcome[1].as_str().unwrap()
}

#[test]
fn save_session_is_true_only_after_the_checkpoint_is_confirmed() {
    let mut plugin = command_outcome_plugin(
        r#"(yinz-command "SaveSession")"#,
        PermissionType::ReadApplicationState,
    );
    let (to_screen, screen) = channels::unbounded();
    plugin.env_mut().senders.to_screen = Some(SenderWithContext::new(to_screen));
    let handler = std::thread::spawn(move || {
        let mut unanswered = None;
        for step in 0..4 {
            let (yinz_bus::screen::ScreenInstruction::SaveSession(_, Some(mut completion)), _) =
                screen.recv().unwrap()
            else {
                panic!("expected a save with a completion")
            };
            match step {
                // The disk writer published the checkpoint.
                0 => completion.confirm(),
                // The disk writer failed and said why.
                1 => completion.set_error_message(
                    "Failed to save session: No space left on device (os error 28)".into(),
                ),
                // Dropped before reaching the disk writer.
                2 => {},
                // Never answered within the deadline.
                _ => unanswered = Some(completion),
            }
        }
        unanswered
    });
    assert_eq!(next_command_outcome(&mut plugin), json!(true));
    let storage = next_command_outcome(&mut plugin);
    assert!(error_outcome(&storage).contains("No space left on device"));
    let dropped = next_command_outcome(&mut plugin);
    assert!(error_outcome(&dropped).contains("Session was not saved"));
    let unconfirmed = next_command_outcome(&mut plugin);
    assert!(error_outcome(&unconfirmed).contains("not confirmed in time"));
    drop(handler.join().unwrap());
}

#[test]
fn floating_pane_visibility_replies_keep_the_screens_reason() {
    for show in [true, false] {
        let command = if show {
            "ShowFloatingPanes"
        } else {
            "HideFloatingPanes"
        };
        let mut plugin = command_outcome_plugin(
            &format!(r#"(yinz-command (hash "{command}" (hash "tab_id" 3)))"#),
            PermissionType::ChangeApplicationState,
        );
        let (to_screen, screen) = channels::unbounded();
        plugin.env_mut().senders.to_screen = Some(SenderWithContext::new(to_screen));
        let handler = std::thread::spawn(move || {
            let mut unanswered = None;
            for step in 0..6 {
                let (instruction, _) = screen.recv().unwrap();
                let (tab_id, mut completion) = match instruction {
                    yinz_bus::screen::ScreenInstruction::ShowFloatingPanes {
                        tab_id,
                        completion: Some(completion),
                        ..
                    } if show => (tab_id, completion),
                    yinz_bus::screen::ScreenInstruction::HideFloatingPanes {
                        tab_id,
                        completion: Some(completion),
                        ..
                    } if !show => (tab_id, completion),
                    other => panic!("unexpected instruction: {other:?}"),
                };
                assert_eq!(tab_id, Some(yinz_types::internal_ids::TabId::new(3)));
                match step {
                    0 => completion.set_exit_status(0),
                    1 => completion.set_exit_status(2),
                    // An existing tab with no selectable floating pane to show.
                    2 => completion.set_exit_status(1),
                    // The screen's missing-tab refusal.
                    3 => {
                        completion.set_exit_status(1);
                        completion.set_error_message("Tab not found".into());
                    },
                    // Acknowledged without a result.
                    4 => {},
                    _ => unanswered = Some(completion),
                }
            }
            unanswered
        });
        assert_eq!(next_command_outcome(&mut plugin), json!(true));
        assert_eq!(next_command_outcome(&mut plugin), json!(false));
        // Hiding never reports 1 without the screen's message: not an empty-tab claim.
        let empty = next_command_outcome(&mut plugin);
        if show {
            assert_eq!(
                error_outcome(&empty),
                "No floating panes to show in this tab"
            );
        } else {
            assert!(error_outcome(&empty).contains("completed without reporting a result"));
        }
        let missing = next_command_outcome(&mut plugin);
        assert_eq!(error_outcome(&missing), "Tab not found");
        let silent = next_command_outcome(&mut plugin);
        assert!(error_outcome(&silent).contains("completed without reporting a result"));
        let unconfirmed = next_command_outcome(&mut plugin);
        assert!(error_outcome(&unconfirmed).contains("not confirmed in time"));
        drop(handler.join().unwrap());
    }
}

#[test]
fn callback_rejects_attachment_and_cancellation_before_decoding() {
    let mut env = env();
    let original = env.client_id;
    let generation = uuid::Uuid::from_u128(9);
    let actor = crate::ClientId::for_attachment(
        9,
        yinz_types::render_negotiation::AttachmentGeneration(*generation.as_bytes()),
    );
    let wire = json!({"Write":{"$yinz-bytes":"!"}});
    env.cancel.store(true, Ordering::Release);
    let reject = |env: &mut PluginEnv, context, message| {
        let owner = env.client_id;
        let error = dispatch(env, Some(context), None, wire.clone()).unwrap_err();
        assert_eq!(error.to_string(), message);
        assert!(!env.cancel_tripped.load(Ordering::Acquire));
        assert_eq!(env.client_id, owner);
    };
    reject(
        &mut env,
        Actor {
            id: 9,
            generation: Some("invalid".into()),
        },
        "invalid Steel callback context",
    );
    reject(
        &mut env,
        actor_context(actor),
        "unknown Steel acting attachment",
    );
    env.client_id = actor;
    let numeric = crate::ClientId::new(9);
    reject(
        &mut env,
        actor_context(numeric),
        "missing Steel acting attachment",
    );
    env.client_id = original;
    env.issued_actors.insert(crate::ClientId::new(8));
    reject(
        &mut env,
        actor_context(numeric),
        "missing Steel acting attachment",
    );
    env.issued_actors.insert(actor);
    reject(
        &mut env,
        Actor {
            id: 9,
            generation: Some(uuid::Uuid::from_u128(10).to_string()),
        },
        "unknown Steel acting attachment",
    );
    assert_eq!(
        dispatch(&mut env, Some(actor_context(actor)), None, wire.clone())
            .unwrap_err()
            .to_string(),
        CANCELLED_BY_HOST
    );
    assert!(env.cancel_tripped.load(Ordering::Acquire));
    assert_eq!(env.client_id, original);

    let mut uncancelled = self::env();
    uncancelled.issued_actors.insert(actor);
    let original = uncancelled.client_id;
    let error = dispatch(&mut uncancelled, Some(actor_context(actor)), None, wire).unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "invalid yinz command or arguments: decode command bytes: invalid binary payload base64"
    );
    assert!(!uncancelled.cancel_tripped.load(Ordering::Acquire));
    assert_eq!(uncancelled.client_id, original);
}

#[test]
fn raw_binary_replies_and_watch_event_keep_compact_wire() {
    use yinz_storage::{data_access::DataAccess, plugin_data_store::private_namespace};
    use yinz_types::{
        data::{
            ApplyReport, AttrDef, AttrKind, DataEntityInfo, DataRows, DataValue, EntityDef,
            FetchRequest, Mutation, Pred, WatchMode,
        },
        internal_ids::{DataRowId, DataWatchId},
    };

    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("bytes.bin"), [0, 128, 255]).unwrap();
    let mut env = env();
    env.plugin_cwd = root.path().to_owned();
    env.data_access = Arc::new(DataAccess::sqlite(root.path()));
    assert!(!env.plugin_config.is_builtin());
    env.set_permissions([PermissionType::ReadFiles, PermissionType::PluginData].into());
    let generation = next_generation().unwrap();
    env.generation = Some(generation);
    let _mailbox = PluginReplies::new(generation);
    let plugin = crate::PluginId::new(42);
    let actor = crate::ClientId::new(8);
    env.plugin_id = plugin;
    env.client_id = actor;
    assert_ne!(actor, env.owner_client_id);
    let (send, observe) = channels::unbounded();
    env.senders.to_plugin = Some(SenderWithContext::new(send));
    let call = |env: &mut PluginEnv, cmd: PluginCommand| {
        dispatch(env, None, None, serde_json::to_value(cmd).unwrap())
    };

    assert_eq!(
        call(
            &mut env,
            PluginCommand::FsRead {
                path: "/host/bytes.bin".into(),
                max_bytes: None,
                offset: None
            }
        )
        .unwrap(),
        json!({"$yinz-bytes": "AID/"}),
    );

    let own = env.data_owner.to_string();
    let own_namespace = private_namespace(&own);
    let foreign = "file:///foreign.scm";
    let shared = "file:///shared.scm";
    let shared_namespace = "shared:wire";
    let definition = |name, bytes| {
        EntityDef::new(name, 2)
            .attr(AttrDef::new("blob", AttrKind::Blob).default(DataValue::Blob(bytes)))
    };
    let own_def = definition("payloads", vec![0, 128, 255]);
    let foreign_def = definition("foreign_payloads", vec![255, 1]);
    let shared_def = definition("shared_payloads", vec![255, 128, 0]);
    call(
        &mut env,
        PluginCommand::DataDefineEntity {
            namespace: None,
            def: own_def.clone(),
            allow_destructive: false,
        },
    )
    .unwrap();
    let store = env.data_access.plugin_data();
    let foreign_namespace = private_namespace(foreign);
    store
        .define_entity(&foreign_namespace, foreign, &foreign_def, false)
        .unwrap();
    store
        .define_entity(shared_namespace, shared, &shared_def, false)
        .unwrap();
    assert_eq!(
        store.catalog(Some(&foreign_namespace)).unwrap(),
        [DataEntityInfo {
            namespace: foreign_namespace,
            owner_plugin: foreign.into(),
            def: foreign_def,
        }]
    );
    assert_eq!(store.catalog(None).unwrap().len(), 3);

    let expected_entry = |namespace: &str, owner: &str, def: &EntityDef, base64: &str| {
        let mut entry = json!({"namespace":namespace,"owner_plugin":owner,"def":def});
        entry["def"]["attrs"][0]["default"]["Blob"] = json!({"$yinz-bytes":base64});
        entry
    };
    let own_wire = expected_entry(&own_namespace, &own, &own_def, "AID/");
    let shared_wire = expected_entry(shared_namespace, shared, &shared_def, "/4AA");
    let catalog = |env: &mut PluginEnv, namespace: Option<&str>| {
        call(
            env,
            PluginCommand::DataCatalog {
                namespace: namespace.map(str::to_owned),
            },
        )
    };
    assert_eq!(catalog(&mut env, None).unwrap(), json!([own_wire]));
    let denied = catalog(&mut env, Some(shared_namespace)).unwrap_err();
    assert!(denied.is::<crate::response::GuestError>());
    assert!(denied
        .to_string()
        .contains("needs the SharedPluginData permission"));
    env.set_permissions(
        [
            PermissionType::ReadFiles,
            PermissionType::PluginData,
            PermissionType::SharedPluginData,
        ]
        .into(),
    );
    let mut entries = catalog(&mut env, None).unwrap().as_array().unwrap().clone();
    entries.sort_by(|a, b| a["def"]["name"].as_str().cmp(&b["def"]["name"].as_str()));
    assert_eq!(entries, [own_wire, shared_wire.clone()]);
    assert_eq!(
        catalog(&mut env, Some(shared_namespace)).unwrap(),
        json!([shared_wire])
    );

    let rows = [
        vec![0, 128, 255],
        vec![255, 128, 0],
        vec![128, 255, 0],
        vec![127, 0, 255],
    ];
    let markers = ["AID/", "/4AA", "gP8A", "fwD/"];
    let report: ApplyReport = serde_json::from_value(
        call(
            &mut env,
            PluginCommand::DataApply {
                namespace: None,
                mutations: rows
                    .iter()
                    .enumerate()
                    .map(|(index, bytes)| {
                        Mutation::put("payloads")
                            .uid(format!("row-{index}"))
                            .set("blob", DataValue::Blob(bytes.clone()))
                            .build()
                    })
                    .collect(),
            },
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(report.rows_written, 4);
    let ids: [DataRowId; 4] = report.ids.try_into().unwrap();
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    let page_wire = |start: usize| {
        json!({
            "columns": ["id","blob"], "truncated": true, "next_cursor": ids[start + 1],
            "rows": ([start, start + 1].map(|i| json!([{"Int":ids[i]}, {"Blob":{"$yinz-bytes":markers[i]}}]))),
        })
    };
    let request = FetchRequest::entity("payloads")
        .select(["id", "blob"])
        .limit(2);
    assert_eq!(
        call(
            &mut env,
            PluginCommand::DataFetch {
                request: request.clone()
            }
        )
        .unwrap(),
        page_wire(0)
    );
    let watch = call(
        &mut env,
        PluginCommand::DataWatch {
            request,
            mode: WatchMode::Rows,
        },
    )
    .unwrap();
    let watch_id: DataWatchId = serde_json::from_value(watch["watch_id"].clone()).unwrap();
    assert_eq!(watch, json!({"watch_id":watch_id, "rows":page_wire(0)}));
    assert_eq!(
        env.watch_generations.lock().unwrap().get(&watch_id),
        Some(&generation)
    );
    assert!(env
        .subscriptions
        .lock()
        .unwrap()
        .contains(&EventType::PluginDataChanged));

    let deletion = call(
        &mut env,
        PluginCommand::DataApply {
            namespace: None,
            mutations: vec![Mutation::delete("payloads", Pred::eq("id", ids[0]))],
        },
    )
    .unwrap();
    assert_eq!(deletion["rows_deleted"], 1);
    let instruction = observe.recv_timeout(Duration::from_secs(5)).unwrap().0;
    let PluginInstruction::PluginReply(recipient, client, recorded_generation, event, reply) =
        instruction
    else {
        panic!("expected a generation-scoped mailbox reply");
    };
    assert_eq!(
        (recipient, client, recorded_generation),
        (plugin, actor, generation)
    );
    assert_eq!(
        event,
        Event::PluginDataChanged {
            watch_id,
            truncated: true,
            rows: DataRows {
                columns: vec!["id".into(), "blob".into()],
                rows: [1, 2]
                    .into_iter()
                    .map(|i| vec![ids[i].into(), DataValue::Blob(rows[i].clone())])
                    .collect(),
                truncated: true,
                next_cursor: Some(ids[2]),
            },
        }
    );
    assert_eq!(reply.claim(), Some((actor, event.clone())));
    assert!(reply.claim().is_none());
    assert_eq!(
        crate::event::event_to_json(&event).unwrap(),
        json!({"PluginDataChanged": {
            "watch_id":watch_id, "rows":page_wire(1), "truncated":true,
        }})
    );
}

#[test]
fn raw_git_probe_reply_preserves_success_pending_and_error() {
    use yinz_bus::pty::PtyInstruction;
    use yinz_types::data::{GetPaneGitProbeResponse, PaneGitProbe};

    const FAILURE: &str = "injected git probe failure: fixture host disappeared";
    let mut env = env();
    env.set_permissions([PermissionType::ReadApplicationState].into());
    for (response, expected) in [
        (
            GetPaneGitProbeResponse::Ok(PaneGitProbe {
                host: "remote.example".into(),
                cwd: "/repo".into(),
                exit_code: Some(128),
                metadata: vec![0, 128, 255],
                config: vec![255, 128, 0],
            }),
            Ok(
                json!({"host":"remote.example", "cwd":"/repo", "exit_code":128,
            "metadata":{"$yinz-bytes":"AID/"}, "config":{"$yinz-bytes":"/4AA"}}),
            ),
        ),
        (GetPaneGitProbeResponse::Pending, Ok(Value::Null)),
        (GetPaneGitProbeResponse::Err(FAILURE.into()), Err(FAILURE)),
    ] {
        let deadline = Duration::from_secs(5);
        let (send, requests) = channels::unbounded();
        let (ready, started) = channels::bounded(1);
        env.senders.to_pty = Some(SenderWithContext::new(send));
        thread::scope(|scope| {
            let responder = scope.spawn(move || {
                ready.send_timeout((), deadline).unwrap();
                let PtyInstruction::GetPaneGitProbe {
                    pane_id,
                    cwd,
                    refresh_token,
                    response_channel,
                } = requests.recv_timeout(deadline).unwrap().0
                else {
                    panic!("expected Git probe instruction");
                };
                response_channel.send_timeout(response, deadline).unwrap();
                (pane_id, cwd, refresh_token)
            });
            started.recv_timeout(deadline).unwrap();
            let result = dispatch(
                &mut env,
                None,
                None,
                json!({"GetPaneGitProbe": {
                    "pane_id":{"Terminal":7}, "cwd":"/requested", "refresh_token":"refresh-1",
                }}),
            );
            env.senders.to_pty.take();
            assert_eq!(
                responder.join().unwrap(),
                (
                    "terminal_7".parse().unwrap(),
                    "/requested".into(),
                    Some("refresh-1".into())
                )
            );
            match expected {
                Ok(expected) => assert_eq!(result.unwrap(), expected),
                Err(expected) => {
                    let error = result.unwrap_err();
                    assert!(error.is::<crate::response::GuestError>(), "{error:#}");
                    assert_eq!(error.to_string(), expected);
                },
            }
        });
    }
}

use crate::response::GuestError;
use yinz_bus::{
    pty::{ClientTabIndexOrPaneId, PtyInstruction},
    screen::ScreenInstruction,
};
use yinz_types::{
    data::*,
    input::command::TerminalAction,
    internal_ids::{DataWatchId, ProcessId, TabId, TerminalId},
};

const WAIT: Duration = Duration::from_secs(10);

fn actor() -> crate::ClientId {
    crate::ClientId::for_attachment(
        9,
        yinz_types::render_negotiation::AttachmentGeneration([7; 16]),
    )
}

fn callback(env: &mut PluginEnv, command: Value) -> Result<Value> {
    let owner = env.client_id;
    env.issued_actors.insert(actor());
    let result = dispatch(env, Some(actor_context(actor())), None, command);
    assert_eq!(env.client_id, owner);
    result
}

fn guest(command: &Value, permission: PermissionType) -> PluginProcess {
    let expression = format!(
        "(yinz-command (yinz-json-parse {}))",
        json!(command.to_string())
    );
    command_outcome_plugin(&expression, permission)
}

fn guest_failure(result: Result<Value>, message: &str) {
    let error = result.unwrap_err();
    assert!(error.is::<GuestError>(), "{error:#}");
    assert_eq!(format!("{error:#}"), message);
}

fn screen_call(
    env: &mut PluginEnv,
    command: Value,
    respond: impl FnOnce(ScreenInstruction) + Send,
) -> Result<Value> {
    let (tx, rx) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(tx));
    thread::scope(|scope| {
        let worker = scope.spawn(|| respond(rx.recv_timeout(WAIT).unwrap().0));
        let result = callback(env, command);
        worker.join().unwrap();
        assert!(rx.try_recv().is_err());
        result
    })
}

fn pty_call(
    env: &mut PluginEnv,
    command: Value,
    respond: impl FnOnce(PtyInstruction) + Send,
) -> Result<Value> {
    let (tx, rx) = channels::unbounded();
    env.senders.to_pty = Some(SenderWithContext::new(tx));
    thread::scope(|scope| {
        let worker = scope.spawn(|| respond(rx.recv_timeout(WAIT).unwrap().0));
        let result = callback(env, command);
        worker.join().unwrap();
        assert!(rx.try_recv().is_err());
        result
    })
}

#[test]
fn typed_dispatch_preserves_guest_and_dispatch_error_text() {
    let mut env = env();
    let command = json!({"GetPanePid":{"pane_id":{"Terminal":7}}});
    assert_eq!(
        callback(&mut env, command.clone()).unwrap_err().to_string(),
        "'GetPanePid' requires 'ReadApplicationState'; request it with RequestPluginPermissions"
    );
    env.set_permissions([PermissionType::ReadApplicationState].into());
    guest_failure(
        pty_call(&mut env, command, |instruction| {
            let PtyInstruction::GetPanePid {
                response_channel, ..
            } = instruction
            else {
                panic!()
            };
            response_channel
                .send(GetPanePidResponse::Err("pane gone".into()))
                .unwrap();
        }),
        "pane gone",
    );
    let error = screen_call(&mut env, json!("GetCellPixelSize"), |request| {
        let ScreenInstruction::GetCellPixelSize {
            response_channel, ..
        } = request
        else {
            panic!()
        };
        response_channel
            .send(Some(yinz_types::pane_size::SizeInPixels {
                width: 0,
                height: 12,
            }))
            .unwrap();
    })
    .unwrap_err();
    assert!(!error.is::<GuestError>());
    assert_eq!(
        format!("{error:#}"),
        "yinz command failed: Cell pixel dimensions must be nonzero"
    );
}

#[test]
fn pane_pid_preserves_signed_bits() {
    let mut env = env();
    env.set_permissions([PermissionType::ReadApplicationState].into());
    let result = pty_call(
        &mut env,
        json!({"GetPanePid":{"pane_id":{"Terminal":7}}}),
        |instruction| {
            let PtyInstruction::GetPanePid {
                pane_id,
                response_channel,
            } = instruction
            else {
                panic!()
            };
            assert_eq!(pane_id.to_string(), "terminal_7");
            response_channel
                .send(GetPanePidResponse::Ok(ProcessId::new(0x80000000)))
                .unwrap();
        },
    );
    assert_eq!(result.unwrap(), json!(-2147483648i64));
}

#[test]
fn running_command_preserves_ordered_pty_arguments() {
    let mut env = env();
    env.set_permissions([PermissionType::ReadApplicationState].into());
    let result = pty_call(
        &mut env,
        json!({"GetPaneRunningCommand":{"pane_id":{"Terminal":7}}}),
        |instruction| {
            let PtyInstruction::GetPaneRunningCommand {
                pane_id,
                response_channel,
            } = instruction
            else {
                panic!()
            };
            assert_eq!(pane_id.to_string(), "terminal_7");
            response_channel
                .send(GetPaneRunningCommandResponse::Ok(vec![
                    "/usr/bin/true".into(),
                    "--label".into(),
                    "two words".into(),
                    "last".into(),
                ]))
                .unwrap();
        },
    );
    assert_eq!(
        result.unwrap(),
        json!(["/usr/bin/true", "--label", "two words", "last"])
    );
}

#[test]
fn move_to_tab_returns_affected_id_or_null() {
    let mut env = env();
    env.set_permissions([PermissionType::ChangeApplicationState].into());
    for focus in [false, true] {
        for success in [true, false] {
            let result = screen_call(
                &mut env,
                json!({"BreakPanesToTabWithId":[[{"Terminal":7}],41,focus]}),
                |instruction| {
                    let ScreenInstruction::BreakPanesToTab {
                        pane_ids,
                        tab: yinz_bus::screen::TabTarget::Id(tab_id),
                        should_change_focus_to_target_tab,
                        client_id,
                        completion_tx: Some(mut done),
                    } = instruction
                    else {
                        panic!()
                    };
                    assert_eq!(client_id, actor());
                    assert_eq!(pane_ids, [PaneId::Terminal(TerminalId::new(7))]);
                    assert_eq!(tab_id, TabId::new(41));
                    assert_eq!(should_change_focus_to_target_tab, focus);
                    if success {
                        done.set_affected_tab_id(TabId::new(41));
                    }
                },
            )
            .unwrap();
            assert_eq!(result, if success { json!(41) } else { Value::Null });
        }
    }
}

fn scrollback(response: PaneScrollbackResponse) -> Result<Value> {
    let mut env = env();
    env.set_permissions([PermissionType::ReadPaneContents].into());
    screen_call(
        &mut env,
        json!({"GetPaneScrollback":{"pane_id":{"Terminal":7},"get_full_scrollback":true}}),
        |instruction| {
            let ScreenInstruction::GetPaneScrollback {
                pane_id,
                client_id,
                get_full_scrollback,
                response_channel,
            } = instruction
            else {
                panic!()
            };
            assert_eq!(client_id, actor());
            assert_eq!(pane_id.to_string(), "terminal_7");
            assert!(get_full_scrollback);
            response_channel.send(response).unwrap();
        },
    )
}

fn contents(column: usize) -> PaneContents {
    use yinz_types::position::Position;
    PaneContents {
        lines_above_viewport: vec!["before".into()],
        lines_below_viewport: vec!["after".into()],
        viewport: vec!["visible".into()],
        selected_text: Some(SelectedText {
            start: Position::new(-1, 2),
            end: Position {
                column: yinz_types::position::Column::new(column),
                ..Position::default()
            },
        }),
        cursor: Some((3, 0).into()),
        last_output_ms_ago: Some(yinz_types::units::ElapsedMillis::new(17)),
        is_scrolled: true,
    }
}

#[test]
fn scrollback_returns_literal_selection_and_cursor() {
    assert_eq!(
        scrollback(PaneScrollbackResponse::Ok(contents(6))).unwrap(),
        json!({"lines_above_viewport":["before"],"lines_below_viewport":["after"],"viewport":["visible"],"selected_text":{"start":{"line":-1,"column":2},"end":{"line":0,"column":6}},"cursor":[3,0],"last_output_ms_ago":17,"is_scrolled":true})
    );
}

#[test]
fn unrepresentable_scrollback_returns_null_and_preserves_errors() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(
        scrollback(PaneScrollbackResponse::Ok(contents(usize::MAX))).unwrap(),
        Value::Null
    );
    guest_failure(
        scrollback(PaneScrollbackResponse::Err("scrollback unavailable".into())),
        "scrollback unavailable",
    );
}

#[test]
fn dump_session_layout_preserves_literal_nullable_metadata_and_error() {
    let mut env = env();
    env.set_permissions([PermissionType::ReadApplicationState].into());
    for layout_result in [
        Ok("layout { pane; }".into()),
        Err("layout unavailable".into()),
    ] {
        let success = layout_result.is_ok();
        let result = screen_call(
            &mut env,
            json!({"DumpSessionLayout":{"tab_index":null}}),
            |instruction| {
                let ScreenInstruction::DumpLayoutToPlugin {
                    response_channel,
                    tab_index: None,
                    ..
                } = instruction
                else {
                    panic!()
                };
                response_channel
                    .send(crate::DumpSessionLayoutResponse {
                        layout_result,
                        metadata: None,
                    })
                    .unwrap();
            },
        );
        if success {
            assert_eq!(
                result.unwrap(),
                json!({"layout":"layout { pane; }","metadata":null})
            );
        } else {
            guest_failure(result, "layout unavailable");
        }
    }
}

#[test]
fn layout_file_mutations_return_true_after_disk_effects() {
    let root = tempfile::tempdir().unwrap();
    let mut env = env();
    env.layout_dir = Some(root.path().canonicalize().unwrap());
    env.set_permissions(
        [
            PermissionType::ChangeApplicationState,
            PermissionType::RunCommands,
            PermissionType::OpenFiles,
            PermissionType::OpenTerminalsOrPlugins,
        ]
        .into(),
    );
    let old = root.path().join("first.kdl");
    let new = root.path().join("second.kdl");
    assert_eq!(callback(&mut env,json!({"SaveLayout":{"layout_name":"first","layout_kdl":"layout {\n pane name=\"sample\"\n}\n","overwrite":false}})).unwrap(),json!(true));
    let saved = std::fs::read_to_string(&old).unwrap();
    assert!(saved.contains("sample"));
    assert_eq!(
        callback(
            &mut env,
            json!({"RenameLayout":{"old_layout_name":"first","new_layout_name":"second"}})
        )
        .unwrap(),
        json!(true)
    );
    assert!(!old.exists());
    assert_eq!(std::fs::read_to_string(&new).unwrap(), saved);
    env.set_permissions([PermissionType::ChangeApplicationState].into());
    assert_eq!(
        callback(&mut env, json!({"DeleteLayout":{"layout_name":"second"}})).unwrap(),
        json!(true)
    );
    assert!(!new.exists());
}

#[test]
fn last_save_returns_elapsed_milliseconds_or_null() {
    let mut env = env();
    env.set_permissions([PermissionType::ReadApplicationState].into());
    let now = || {
        u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap()
    };
    let past = now() - 12345;
    let (send, requests) = channels::unbounded();
    env.senders.to_plugin = Some(SenderWithContext::new(send));
    let handler = thread::spawn(move || {
        for saved in [None, Some(past), Some(u64::MAX)] {
            let PluginInstruction::GetLastSessionSaveTime { response_channel } =
                requests.recv_timeout(WAIT).unwrap().0
            else {
                panic!()
            };
            response_channel.send(saved).unwrap();
        }
    });
    let mut query = || callback(&mut env, json!("CurrentSessionLastSavedTime")).unwrap();
    assert_eq!(query(), Value::Null);
    let lower = now() - past;
    let elapsed = query().as_u64().unwrap();
    assert!((lower..=now() - past).contains(&elapsed));
    assert_eq!(query(), json!(0));
    handler.join().unwrap();
}

#[test]
fn direct_fs_read_preserves_raw_bytes() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("bytes"), [0, 128, 255]).unwrap();
    let mut env = env();
    env.plugin_cwd = root.path().to_owned();
    env.set_permissions([PermissionType::ReadFiles].into());
    let command = PluginCommand::FsRead {
        path: "/host/bytes".into(),
        max_bytes: None,
        offset: None,
    };
    assert_eq!(
        run_plugin_command(&mut env, command).unwrap(),
        DecodedResponse::Bytes(vec![0, 128, 255])
    );
}

fn before_launch(env: &mut PluginEnv, command: &Value, permission: PermissionType) {
    let kind = command.as_object().unwrap().keys().next().unwrap();
    assert_eq!(
        callback(env, command.clone()).unwrap_err().to_string(),
        format!("'{kind}' requires '{permission}'; request it with RequestPluginPermissions")
    );
    if kind.ends_with("InNewTab") {
        assert_eq!(
            run_plugin_command(env, serde_json::from_value(command.clone()).unwrap())
                .unwrap()
                .expect_json(),
            json!({"pane_id":null,"tab_id":null})
        );
    }
    env.set_permissions([permission].into());
}

#[test]
fn command_new_tab_preparation_decline_is_bare_null() {
    let mut env = env();
    let root = tempfile::tempdir().unwrap();
    env.paths = private_paths(root.path());
    let path =
        yinz_agent_runtime::pi::pi_extension_path(&env.paths.agent_environment().xdg_data_dir);
    std::fs::create_dir_all(&path).unwrap();
    let command = json!({"OpenCommandPaneInNewTab":[{"path":"pi","args":["--extension",yinz_agent_runtime::pi::EXTENSION_ARGUMENT]},{}]});
    let (tx, rx) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(tx));
    before_launch(&mut env, &command, PermissionType::RunCommands);
    assert!(rx.try_recv().is_err());
    assert_eq!(callback(&mut env, command).unwrap(), Value::Null);
    let ScreenInstruction::PluginNotify { text, .. } = rx.try_recv().unwrap().0 else {
        panic!()
    };
    assert!(text.contains("Pi reporting"));
    assert!(rx.try_recv().is_err());
}

#[test]
fn invalid_plugin_new_tab_returns_both_null_keys() {
    let mut env = env();
    let command = json!({"OpenPluginPaneInNewTab":{"plugin_url":"file:/unsupported.lua","configuration":{},"context":{}}});
    let (tx, rx) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(tx));
    before_launch(&mut env, &command, PermissionType::OpenTerminalsOrPlugins);
    assert_eq!(
        callback(&mut env, command).unwrap(),
        json!({"tab_id":null,"pane_id":null})
    );
    assert!(rx.try_recv().is_err());
}

#[test]
fn editor_new_tab_keeps_absent_pane_key() {
    let mut env = env();
    let command = json!({"OpenEditorPaneInNewTab":[{"path":"/host/input"},{}]});
    before_launch(&mut env, &command, PermissionType::OpenFiles);
    let result = screen_call(&mut env, command, |request| {
        let ScreenInstruction::NewTab(request) = request else {
            panic!("{request:?}")
        };
        let yinz_bus::screen::NewTabRequest {
            initial_panes: Some(panes),
            should_change_focus_to_new_tab: true,
            client_id: client,
            completion_tx: Some(mut done),
            ..
        } = *request
        else {
            panic!("{request:?}")
        };
        assert_eq!(client, actor());
        assert_eq!(panes.len(), 1);
        done.set_affected_tab_id(TabId::new(29));
    });
    assert_eq!(result.unwrap(), json!({"tab_id":29,"pane_id":null}));
}

#[test]
fn granted_floating_plugin_decline_returns_bare_null() {
    let mut command = json!({"OpenPluginPaneFloating":{"plugin_url":"file:/unsupported.lua","configuration":{},"floating_pane_coordinates":null,"context":{}}});
    let mut env = env();
    let (tx, rx) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(tx));
    let permission = PermissionType::OpenTerminalsOrPlugins;
    before_launch(&mut env, &command, permission);
    assert_eq!(callback(&mut env, command.clone()).unwrap(), Value::Null);
    assert_eq!(
        run_plugin_command(&mut env, serde_json::from_value(command.clone()).unwrap()).unwrap(),
        DecodedResponse::Json(Value::Null)
    );
    let mut plugin = guest(&command, permission);
    plugin.env_mut().senders.to_screen = env.senders.to_screen.clone();
    assert_eq!(next_command_outcome(&mut plugin), Value::Null);
    assert!(rx.try_recv().is_err());
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("reader.scm");
    std::fs::write(&path, "(yinz-declare-pane)").unwrap();
    command["OpenPluginPaneFloating"]["plugin_url"] = json!(format!("file:{}", path.display()));
    let result = screen_call(&mut env, command, |request| {
        let ScreenInstruction::NewFloatingPluginPane(request) = request else {
            panic!("{request:?}")
        };
        let yinz_bus::screen::NewFloatingPluginPaneRequest {
            client_id: client,
            completion_tx: Some(done),
            ..
        } = *request
        else {
            panic!("{request:?}")
        };
        assert_eq!(client, actor());
        drop(done);
    });
    assert_eq!(result.unwrap(), Value::Null);
}

#[test]
fn terminal_placement_returns_routed_identity_or_null() {
    for (editor, name, permission) in [
        (
            false,
            "OpenCommandPaneInPlaceOfPaneId",
            PermissionType::RunCommands,
        ),
        (
            true,
            "OpenEditPaneInPlaceOfPaneId",
            PermissionType::OpenFiles,
        ),
    ] {
        let mut env = env();
        let command = json!({(name):[{"Terminal":7},{"path":"/usr/bin/true"},true,{}]});
        before_launch(&mut env, &command, permission);
        for placed in [true, false] {
            let result = pty_call(&mut env, command.clone(), |request| {
                let PtyInstruction::SpawnInPlaceTerminal(
                    Some(action),
                    _,
                    _,
                    ClientTabIndexOrPaneId::PaneId(target),
                    Some(mut done),
                ) = request
                else {
                    panic!("{request:?}")
                };
                assert_eq!(target.to_string(), "terminal_7");
                assert_eq!(matches!(action, TerminalAction::OpenFile(_)), editor);
                if placed {
                    done.set_affected_pane_id(PaneId::Terminal(TerminalId::new(32)));
                }
            });
            assert_eq!(
                result.unwrap(),
                if placed {
                    json!({"Terminal":32})
                } else {
                    Value::Null
                }
            );
        }
    }
}

fn checkout_current(placed: bool) {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    std::fs::create_dir(cwd.join("subdir")).unwrap();
    for args in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "--no-gpg-sign",
            "-qm",
            "base",
        ],
    ] {
        assert!(std::process::Command::new("git")
            .current_dir(&cwd)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let command = json!({"OpenCommandPaneInGitCheckoutNearPlugin":[{"path":"/usr/bin/true"},"/host/subdir","Current"]});
    let mut env = env();
    env.plugin_cwd = cwd.clone();
    let (tx, rx) = channels::unbounded();
    env.senders.to_pty = Some(SenderWithContext::new(tx));
    before_launch(&mut env, &command, PermissionType::RunCommands);
    assert!(rx.try_recv().is_err());
    let mut plugin = guest(&command, PermissionType::RunCommands);
    plugin.env_mut().senders.to_pty = env.senders.to_pty.clone();
    plugin.env_mut().plugin_cwd = cwd.clone();
    let id = env.plugin_id;
    let failure = "Yinz did not open the agent pane";
    for boundary in 0..3 {
        let client = if boundary == 1 {
            actor()
        } else {
            env.client_id
        };
        thread::scope(|scope| {
            let handler = scope.spawn(|| {
                let PtyInstruction::SpawnTerminal(
                    Some(TerminalAction::RunCommand(run)),
                    _,
                    NewPanePlacement::Tiled { .. },
                    false,
                    route,
                    Some(mut done),
                    false,
                ) = rx.recv_timeout(WAIT).unwrap().0
                else {
                    panic!()
                };
                assert_eq!(run.command, Path::new("/usr/bin/true"));
                assert_eq!(run.cwd.as_ref(), Some(&cwd));
                let origin = run.originating_plugin.unwrap();
                assert_eq!((origin.plugin_id, origin.client_id), (id, client));
                assert_eq!(
                    route,
                    ClientTabIndexOrPaneId::PaneIdOrClient(PaneId::Plugin(id), client)
                );
                assert!(done.wait_for_agent_start);
                done.set_affected_tab_id(TabId::new(11));
                if placed {
                    done.set_affected_pane_id(PaneId::Terminal(TerminalId::new(37)));
                }
            });
            if boundary == 2 {
                let value = next_command_outcome(&mut plugin);
                if placed {
                    assert_eq!(value, json!({"Terminal":37}));
                } else {
                    assert_eq!(error_outcome(&value), failure);
                }
            } else {
                let result = if boundary == 0 {
                    run_plugin_command(&mut env, serde_json::from_value(command.clone()).unwrap())
                        .map(DecodedResponse::expect_json)
                } else {
                    callback(&mut env, command.clone())
                };
                if placed {
                    assert_eq!(result.unwrap(), json!({"Terminal":37}));
                } else {
                    guest_failure(result, failure);
                }
            }
            handler.join().unwrap();
            assert!(rx.try_recv().is_err());
        });
    }
}

#[test]
fn checkout_current_returns_required_terminal() {
    checkout_current(true)
}

#[test]
fn checkout_current_missing_identity_preserves_guest_error() {
    checkout_current(false)
}

fn multipane_wire() -> Value {
    json!({"id":8,"children":[{"Terminal":7},{"Terminal":9}],"x":3,"y":4,"rows":18,"columns":90,"split":{"direction":"LeftRight","ratio":5000}})
}

fn missing_readback(create: bool) {
    use yinz_types::multipane::MultipaneOperation;
    let mut env = env();
    env.set_permissions(
        [
            PermissionType::ChangeApplicationState,
            PermissionType::OpenTerminalsOrPlugins,
        ]
        .into(),
    );
    let child = json!({"Plugin":{"url":"file:/reader.scm","configuration":{}}});
    let command = if create {
        json!({"CreateMultipane":{"children":[{"Existing":{"Terminal":7}},child],"placement":{"kind":"Dismissible","coordinates":{"x":{"Fixed":3},"y":{"Fixed":4},"width":{"Fixed":90},"height":{"Fixed":18}}},"split":{"direction":"LeftRight","ratio":5000},"focus":null}})
    } else {
        json!({"ReplaceMultipaneChild":{"id":8,"slot":1,"child":child}})
    };
    let (send, screen) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(send));
    let (send, pty) = channels::unbounded();
    env.senders.to_pty = Some(SenderWithContext::new(send));
    let (send, plugins) = channels::unbounded();
    env.senders.to_plugin = Some(SenderWithContext::new(send));
    let handler = thread::spawn(move || {
        let next = || {
            let ScreenInstruction::Multipane {
                operation,
                client_id,
                response,
            } = screen.recv_timeout(WAIT).unwrap().0
            else {
                panic!()
            };
            assert_eq!(client_id, actor());
            (operation, response)
        };
        if create {
            let (op, reply) = next();
            assert!(matches!(op, MultipaneOperation::Validate(_)));
            reply.send(Ok(None)).unwrap();
            let PtyInstruction::SpawnTerminal(_, _, _, true, _, Some(mut done), _) =
                pty.recv_timeout(WAIT).unwrap().0
            else {
                panic!()
            };
            done.set_affected_pane_id(PaneId::Terminal(TerminalId::new(9)));
        }
        let (op, reply) = next();
        if create {
            assert!(matches!(op, MultipaneOperation::Create { .. }));
        } else {
            assert!(matches!(op, MultipaneOperation::Get(_)));
        }
        reply
            .send(Ok(Some(serde_json::from_value(multipane_wire()).unwrap())))
            .unwrap();
        let PluginInstruction::LoadIntoSlot {
            slot, client_id, ..
        } = plugins.recv_timeout(WAIT).unwrap().0
        else {
            panic!()
        };
        assert_eq!(client_id, actor());
        assert_eq!(slot.to_string(), "terminal_9");
        let (op, reply) = next();
        assert!(matches!(op,MultipaneOperation::Get(id) if id.0==8));
        reply.send(Ok(None)).unwrap();
    });
    let result = callback(&mut env, command);
    handler.join().unwrap();
    assert_eq!(result.unwrap(), Value::Null);
}

#[test]
fn create_multipane_missing_readback_is_null() {
    missing_readback(true)
}
#[test]
fn replace_multipane_child_missing_readback_is_null() {
    missing_readback(false)
}

#[test]
fn update_multipane_returns_container_or_error() {
    use yinz_types::multipane::MultipaneOperation;
    let mut env = env();
    env.set_permissions([PermissionType::ChangeApplicationState].into());
    for exists in [true, false] {
        let result = screen_call(
            &mut env,
            json!({"UpdateMultipane":{"id":8,"coordinates":null,"split":null,"override_user_placement":false}}),
            |request| {
                let ScreenInstruction::Multipane {
                    operation: MultipaneOperation::Update(_),
                    response,
                    client_id,
                } = request
                else {
                    panic!()
                };
                assert_eq!(client_id, actor());
                response
                    .send(if exists {
                        Ok(Some(serde_json::from_value(multipane_wire()).unwrap()))
                    } else {
                        Err("missing".into())
                    })
                    .unwrap();
            },
        );
        if exists {
            assert_eq!(result.unwrap(), multipane_wire());
        } else {
            guest_failure(result, "missing");
        }
    }
}

fn private_paths(root: &Path) -> Arc<yinz_runtime::RuntimePaths> {
    Arc::new(
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root)).unwrap(),
    )
}

use yinz_storage::data_access::{DataAccess, PluginDataBackend};
use yinz_storage::plugin_data_store::private_namespace;

#[test]
fn shared_namespace_denial_and_conflict_keep_guest_text() {
    let root = tempfile::tempdir().unwrap();
    let mut env = env();
    env.data_access = Arc::new(DataAccess::sqlite(root.path()));
    env.set_permissions([PermissionType::PluginData].into());
    guest_failure(callback(&mut env,json!({"DataCatalog":{"namespace":"shared:other"}})),
        "reading or writing the shared namespace `shared:other` needs the SharedPluginData permission");
    let def = EntityDef::new("records", 1).attr(AttrDef::new("body", AttrKind::Text));
    run_plugin_command(
        &mut env,
        PluginCommand::DataDefineEntity {
            namespace: None,
            def,
            allow_destructive: false,
        },
    )
    .unwrap();
    let command = json!(PluginCommand::DataApply {
        namespace: None,
        mutations: vec![Mutation::put("records")
            .uid("one")
            .set("body", "first")
            .expect_absent()
            .build()]
    });
    callback(&mut env, command.clone()).unwrap();
    guest_failure(callback(&mut env,command),"data conflict: a row of `records` this write expected not to exist is already there; re-read it and decide again");
}

const TOO_LARGE: usize = 67_108_865;

fn with_oversized_git_probe(plugin: &mut PluginProcess, check: impl FnOnce(&mut PluginProcess)) {
    // Prepare one reply per call, outside the host's 100 ms PTY response window.
    let response = GetPaneGitProbeResponse::Ok(PaneGitProbe {
        host: "local".into(),
        cwd: "/repo".into(),
        exit_code: Some(0),
        metadata: vec![1; TOO_LARGE],
        config: vec![],
    });
    let (tx, rx) = channels::unbounded();
    let (ready, started) = channels::bounded(1);
    plugin.env_mut().senders.to_pty = Some(SenderWithContext::new(tx));
    thread::scope(|scope| {
        let responder = scope.spawn(move || {
            ready.send_timeout((), WAIT).unwrap();
            let PtyInstruction::GetPaneGitProbe {
                response_channel, ..
            } = rx.recv_timeout(WAIT).unwrap().0
            else {
                panic!("expected Git probe instruction");
            };
            response_channel.send_timeout(response, WAIT).unwrap();
        });
        started.recv_timeout(WAIT).unwrap();
        check(plugin);
        plugin.env_mut().senders.to_pty.take();
        responder.join().unwrap();
    });
}

#[test]
fn git_probe_encoding_error_keeps_guest_chain() {
    let wire =
        json!({"GetPaneGitProbe":{"pane_id":{"Terminal":7},"cwd":"/repo","refresh_token":null}});
    let mut plugin = guest(&wire, PermissionType::ReadApplicationState);
    let expected = "encoding GetPaneGitProbe success reply: binary slot GitMetadata: binary payload exceeds 67108864 decoded bytes";
    with_oversized_git_probe(&mut plugin, |plugin| {
        guest_failure(callback(plugin.env_mut(), wire), expected);
    });
    with_oversized_git_probe(&mut plugin, |plugin| {
        assert_eq!(error_outcome(&next_command_outcome(plugin)), expected);
    });
}

// Only the initial fetch is oversized. Every refresh returns a distinct small
// value so registration is observable even after a failed response.
struct ReplyBackend {
    namespace: String,
    fetches: AtomicU64,
}
impl PluginDataBackend for ReplyBackend {
    fn fetch(&self, _: &str, request: &FetchRequest) -> Result<DataRows, DataError> {
        let n = self.fetches.fetch_add(1, Ordering::Relaxed);
        if n == 0 && request.entity == "missing" {
            return Err(DataError::Storage("initial fetch failed".into()));
        }
        let bytes = if n == 0 {
            vec![1; TOO_LARGE]
        } else {
            n.to_le_bytes().to_vec()
        };
        Ok(DataRows {
            columns: vec!["contents".into()],
            rows: vec![vec![DataValue::Blob(bytes)]],
            truncated: false,
            next_cursor: None,
        })
    }
    fn catalog(&self, _: Option<&str>) -> Result<Vec<DataEntityInfo>, DataError> {
        Ok(vec![DataEntityInfo {
            namespace: self.namespace.clone(),
            owner_plugin: "test".into(),
            def: EntityDef::new("records", 1).attr(
                AttrDef::new("contents", AttrKind::Blob)
                    .default(DataValue::Blob(vec![1; TOO_LARGE])),
            ),
        }])
    }
    fn count(&self, _: &str, _: &FetchRequest) -> Result<u64, DataError> {
        unreachable!()
    }
    fn define_entity(
        &self,
        _: &str,
        _: &str,
        _: &EntityDef,
        _: bool,
    ) -> Result<DataSchemaInfo, DataError> {
        unreachable!()
    }
    fn apply(&self, _: &str, _: &[Mutation]) -> Result<ApplyReport, DataError> {
        unreachable!()
    }
}

fn fresh_backend(env: &mut PluginEnv) {
    env.data_access = Arc::new(DataAccess::from_backend(Arc::new(ReplyBackend {
        namespace: private_namespace(env.data_owner.as_str()),
        fetches: AtomicU64::new(0),
    })));
}
fn data_failure(command: PluginCommand, expected: &str) {
    let wire = json!(command);
    let mut plugin = guest(&wire, PermissionType::PluginData);
    fresh_backend(plugin.env_mut());
    guest_failure(callback(plugin.env_mut(), wire), expected);
    fresh_backend(plugin.env_mut());
    assert_eq!(error_outcome(&next_command_outcome(&mut plugin)), expected);
}
#[test]
fn data_fetch_encoding_error_keeps_guest_chain() {
    data_failure(PluginCommand::DataFetch{request:FetchRequest::entity("records")},
        "encoding DataFetch success reply: binary slot RowBlob: binary payload exceeds 67108864 decoded bytes");
}
#[test]
fn data_catalog_encoding_error_keeps_guest_chain() {
    data_failure(PluginCommand::DataCatalog{namespace:None},
        "encoding DataCatalog success reply: binary slot CatalogDefault: binary payload exceeds 67108864 decoded bytes");
}

fn watch_wire(entity: &str) -> Value {
    json!(PluginCommand::DataWatch {
        request: FetchRequest::entity(entity),
        mode: WatchMode::Rows
    })
}

fn assert_registered(env: &PluginEnv, id: DataWatchId, client: crate::ClientId) {
    assert_eq!(
        env.watch_generations.lock().unwrap().get(&id).copied(),
        env.generation
    );
    assert!(env
        .subscriptions
        .lock()
        .unwrap()
        .contains(&EventType::PluginDataChanged));
    let changes = env
        .data_access
        .plugin_data()
        .refresh_watches(
            &private_namespace(env.data_owner.as_str()),
            &["records".into()].into(),
        )
        .unwrap();
    assert_eq!(changes.len(), 1);
    let change = &changes[0];
    assert_eq!(
        (change.watch_id, change.plugin_id, change.client_id),
        (id, env.plugin_id, client)
    );
}
fn assert_unregistered(env: &PluginEnv, entity: &str, subscribed: bool) {
    assert!(env.watch_generations.lock().unwrap().is_empty());
    assert_eq!(
        env.subscriptions
            .lock()
            .unwrap()
            .contains(&EventType::PluginDataChanged),
        subscribed
    );
    assert!(env
        .data_access
        .plugin_data()
        .refresh_watches(
            &private_namespace(env.data_owner.as_str()),
            &[entity.into()].into()
        )
        .unwrap()
        .is_empty());
}

#[test]
fn failed_watch_registration_keeps_store_generation_and_subscription_unchanged() {
    let mut env = env();
    env.set_permissions([PermissionType::PluginData].into());
    env.generation = Some(next_generation().unwrap());
    fresh_backend(&mut env);
    assert_unregistered(&env, "missing", false);
    guest_failure(
        callback(&mut env, watch_wire("missing")),
        "initial fetch failed",
    );
    assert_unregistered(&env, "missing", false);
}

#[test]
fn data_watch_encoding_error_preserves_registered_watch_and_guest_chain() {
    let expected="encoding DataWatch success reply: binary slot RowBlob: binary payload exceeds 67108864 decoded bytes";
    for supervised in [false, true] {
        let wire = watch_wire("records");
        let mut plugin = guest(&wire, PermissionType::PluginData);
        let generation = plugin.generation();
        let env = plugin.env_mut();
        fresh_backend(env);
        let (send, receive) = channels::unbounded();
        env.senders.to_plugin = Some(SenderWithContext::new(send));
        assert_unregistered(env, "records", false);
        crate::yinz_exports::WATCH_REGISTERED
            .set(Some(|env, id| assert_registered(env, id, env.client_id)));
        let client = if supervised {
            let client = env.client_id;
            assert_eq!(error_outcome(&next_command_outcome(&mut plugin)), expected);
            client
        } else {
            assert_ne!(env.client_id, actor());
            guest_failure(callback(env, wire), expected);
            actor()
        };
        assert!(crate::yinz_exports::WATCH_REGISTERED.take().is_none());
        let env = plugin.env_mut();
        let id = DataWatchId::new(1);
        assert_registered(env, id, client);
        crate::yinz_exports::notify_data_watchers(
            env.data_access.plugin_data(),
            &env.watch_generations,
            &env.senders,
            &private_namespace(env.data_owner.as_str()),
            &["records".into()].into(),
        );
        let PluginInstruction::PluginReply(recipient, who, epoch, event, reply) =
            receive.recv_timeout(WAIT).unwrap().0
        else {
            panic!()
        };
        assert_eq!((recipient, who, epoch), (env.plugin_id, client, generation));
        assert!(matches!(event,Event::PluginDataChanged{watch_id,..} if watch_id==id));
        assert!(receive.try_recv().is_err());
        if supervised {
            plugin.dispose_with_cleanup(false);
            assert!(reply.claim().is_none());
            // Disposal drops the mailbox and watches. The retired environment
            // retains its subscriptions until the environment itself is dropped.
            assert_unregistered(plugin.env(), "records", true);
        } else {
            assert_eq!(reply.claim(), Some((client, event)));
            assert_eq!(
                callback(env, json!({"DataUnwatch":{"watch_id":1}})).unwrap(),
                json!(true)
            );
            assert_unregistered(env, "records", true);
        }
    }
}

fn finder_request(cwd: &Path, check: impl FnOnce(yinz_types::pick::PickRequest)) {
    let mut env = env();
    env.set_permissions([PermissionType::MessageAndLaunchOtherPlugins].into());
    let (tx, rx) = channels::unbounded();
    env.senders.to_plugin = Some(SenderWithContext::new(tx));
    let (tx, pty) = channels::unbounded();
    env.senders.to_pty = Some(SenderWithContext::new(tx));
    let wire = json!({"Pick":{"Start":{"request_id":"one","options":{"kind":"file","roots":null,"extensions":["pdf"],"timeoutMs":30000,"hidden":true}}}});
    let start = screen_call(&mut env, wire, |request| {
        let ScreenInstruction::GetFocusedPaneInfo {
            client_id,
            response_channel,
        } = request
        else {
            panic!()
        };
        assert_eq!(client_id, actor());
        response_channel
            .send(GetFocusedPaneInfoResponse::Ok {
                tab_id: TabId::new(0),
                pane_id: PaneId::Terminal(TerminalId::new(7)),
            })
            .unwrap();
        let PtyInstruction::GetPaneCwd {
            response_channel, ..
        } = pty.recv_timeout(WAIT).unwrap().0
        else {
            panic!()
        };
        response_channel
            .send(GetPaneCwdResponse::Ok(cwd.to_owned()))
            .unwrap();
    });
    assert_eq!(start.unwrap(), Value::Null);
    let PluginInstruction::Pick {
        command,
        cwd: focused,
        client_id,
        ..
    } = rx.try_recv().unwrap().0
    else {
        panic!()
    };
    assert_eq!(client_id, actor());
    assert_eq!(focused, cwd);
    crate::plugin_bridge::picker::with_open_picker(focused, command, check);
    assert_eq!(
        callback(
            &mut env,
            json!({"Pick":{"Cancel":{"request_id":"one","timeout":false}}})
        )
        .unwrap(),
        Value::Null
    );
    assert!(matches!(
        rx.try_recv().unwrap().0,
        PluginInstruction::Pick {
            command: yinz_types::pick::PickCommand::Cancel { .. },
            ..
        }
    ));
}

#[test]
fn picker_request_preserves_literal_options_cwd_and_nulls() {
    let mut plugin = guest(
        &json!({"Pick":"Request"}),
        PermissionType::ReadApplicationState,
    );
    assert_eq!(next_command_outcome(&mut plugin), Value::Null);
    finder_request(Path::new("/work"), |request| {
        plugin.env_mut().pick_request = Some(request);
        let expected = json!({"options":{"kind":"file","roots":null,"extensions":["pdf"],"timeoutMs":30000,"hidden":true},"cwd":"/work"});
        assert_eq!(
            callback(plugin.env_mut(), json!({"Pick":"Request"})).unwrap(),
            expected
        );
        assert_eq!(next_command_outcome(&mut plugin), expected);
    });
}

#[cfg(unix)]
#[test]
fn picker_request_non_utf8_cwd_keeps_guest_error() {
    use std::os::unix::ffi::OsStrExt;
    let root = tempfile::tempdir().unwrap();
    let cwd = root
        .path()
        .join(std::ffi::OsStr::from_bytes(b"folder-\xff"));
    // Only the PTY reply needs the native bytes. APFS rejects this directory name.
    let wire = json!({"Pick":"Request"});
    let mut plugin = guest(&wire, PermissionType::ReadApplicationState);
    finder_request(&cwd, |request| {
        assert_eq!(request.cwd, cwd);
        plugin.env_mut().pick_request = Some(request);
        let expected =
            "yinz's answer could not be serialized: path contains invalid UTF-8 characters";
        guest_failure(callback(plugin.env_mut(), wire), expected);
        assert_eq!(error_outcome(&next_command_outcome(&mut plugin)), expected);
    });
}

fn mutation(root: &Path, wire: &Value) -> PluginProcess {
    let mut plugin = guest(wire, PermissionType::ReadApplicationState);
    plugin.env_mut().paths = private_paths(root);
    std::fs::create_dir_all(plugin.env().paths.socket_dir()).unwrap();
    plugin
}

fn require_change(plugin: &mut PluginProcess, wire: &Value) {
    let name = wire
        .as_str()
        .unwrap_or_else(|| wire.as_object().unwrap().keys().next().unwrap());
    let expected = format!(
        "'{name}' requires 'ChangeApplicationState'; request it with RequestPluginPermissions"
    );
    assert_eq!(
        callback(plugin.env_mut(), wire.clone())
            .unwrap_err()
            .to_string(),
        expected
    );
    assert_eq!(error_outcome(&next_command_outcome(plugin)), expected);
    plugin
        .env_mut()
        .set_permissions([PermissionType::ChangeApplicationState].into());
}

fn checkpoint(env: &PluginEnv, name: &str) -> std::path::PathBuf {
    let folder = env.paths.session_info_dir().join(name);
    yinz_runtime::session_checkpoint::write_checkpoint(
        &folder,
        "",
        &("layout { pane; }".into(), Default::default()),
    )
    .unwrap();
    folder
}

fn operation_error(plugin: &mut PluginProcess, wire: &Value, prefix: &str) {
    let error = callback(plugin.env_mut(), wire.clone()).unwrap_err();
    assert!(error.is::<GuestError>(), "{error:#}");
    assert!(error.to_string().starts_with(prefix), "{error:#}");
    assert_eq!(
        error_outcome(&next_command_outcome(plugin)),
        error.to_string()
    );
}

#[test]
fn kill_sessions_replies_true_after_acknowledgment() {
    use std::io::{Read, Write};
    let root = tempfile::tempdir().unwrap();
    let wire = json!({"KillSessionsAndReply":["other"]});
    let mut plugin = mutation(root.path(), &wire);
    let socket = plugin.env().paths.socket_dir().join("other");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    require_change(&mut plugin, &wire);
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    for supervised in [false, true] {
        thread::scope(|scope| {
            let (send, acked) = channels::bounded(1);
            let listener = &listener;
            let peer = scope.spawn(move || {
                let deadline = Instant::now() + WAIT;
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < deadline =>
                        {
                            thread::yield_now()
                        },
                        Err(e) => panic!("{e}"),
                    }
                };
                // macOS can inherit the listener's nonblocking mode on accept.
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(WAIT)).unwrap();
                stream.set_write_timeout(Some(WAIT)).unwrap();
                let mut len = [0; 4];
                stream.read_exact(&mut len).unwrap();
                let mut payload = vec![0; u32::from_le_bytes(len) as usize];
                stream.read_exact(&mut payload).unwrap();
                assert!(!payload.is_empty());
                send.send(()).unwrap();
                stream.write_all(&[0; 4]).unwrap();
            });
            let result = if supervised {
                next_command_outcome(&mut plugin)
            } else {
                callback(plugin.env_mut(), wire.clone()).unwrap()
            };
            acked.try_recv().unwrap();
            peer.join().unwrap();
            assert_eq!(result, json!(true));
        });
    }
    drop(listener);
    std::fs::remove_file(socket).unwrap();
    operation_error(&mut plugin, &wire, "Failed to kill session other:");
}

#[test]
fn delete_dead_session_replies_true_after_removal() {
    let root = tempfile::tempdir().unwrap();
    let wire = json!({"DeleteDeadSessionAndReply":"other"});
    let mut plugin = mutation(root.path(), &wire);
    let dir = checkpoint(plugin.env(), "other");
    require_change(&mut plugin, &wire);
    assert!(dir.exists());
    assert_eq!(
        callback(plugin.env_mut(), wire.clone()).unwrap(),
        json!(true)
    );
    assert!(!dir.exists());
    checkpoint(plugin.env(), "other");
    assert_eq!(next_command_outcome(&mut plugin), json!(true));
    assert!(!dir.exists());
    operation_error(&mut plugin, &wire, "Failed to delete dead session:");
}

fn held_bulk(plugin: &mut PluginProcess, supervised: bool, timeout: bool) {
    let dead = [
        checkpoint(plugin.env(), "first"),
        checkpoint(plugin.env(), "second"),
    ];
    let (entered, entry) = channels::bounded(1);
    let (release, resume) = channels::bounded(1);
    let (finished, complete) = channels::bounded(1);
    let (returned, replies) = channels::bounded(1);
    crate::yinz_exports::DELETE_BARRIER.set(Some(crate::yinz_exports::DeleteBarrier {
        entered,
        release: resume,
        finished,
    }));
    thread::scope(|scope| {
        let folders = &dead;
        let observer = scope.spawn(move || {
            entry.recv_timeout(WAIT).unwrap();
            if timeout {
                replies.recv_timeout(WAIT).unwrap();
            } else {
                assert!(replies.try_recv().is_err());
            }
            assert!(folders.iter().all(|path| path.exists()));
            release.send(()).unwrap();
        });
        let result = if supervised {
            Ok(next_command_outcome(plugin))
        } else {
            callback(plugin.env_mut(), json!("DeleteAllDeadSessionsAndReply"))
        };
        returned.send(()).ok();
        if timeout {
            if supervised {
                assert_eq!(
                    error_outcome(&result.unwrap()),
                    "Timed out deleting dead sessions"
                );
            } else {
                guest_failure(result, "Timed out deleting dead sessions");
            }
            complete.recv_timeout(WAIT).unwrap();
        } else {
            complete.try_recv().unwrap();
            assert_eq!(result.unwrap(), json!(true));
        }
        observer.join().unwrap();
    });
    assert!(dead.iter().all(|path| !path.exists()));
}

#[test]
fn delete_all_dead_sessions_waits_for_filesystem_completion() {
    let root = tempfile::tempdir().unwrap();
    let wire = json!("DeleteAllDeadSessionsAndReply");
    let mut plugin = mutation(root.path(), &wire);
    let live = checkpoint(plugin.env(), "live");
    let _listener =
        std::os::unix::net::UnixListener::bind(plugin.env().paths.socket_dir().join("live"))
            .unwrap();
    let saved = checkpoint(plugin.env(), "first");
    require_change(&mut plugin, &wire);
    assert!(saved.exists());
    for supervised in [false, true] {
        held_bulk(&mut plugin, supervised, false);
        assert!(live.exists());
    }
}

#[test]
fn bulk_delete_preserves_timeout_and_inventory_errors() {
    let root = tempfile::tempdir().unwrap();
    let wire = json!("DeleteAllDeadSessionsAndReply");
    let mut plugin = mutation(root.path(), &wire);
    plugin
        .env_mut()
        .set_permissions([PermissionType::ChangeApplicationState].into());
    for supervised in [false, true] {
        held_bulk(&mut plugin, supervised, true);
    }
    let saved = checkpoint(plugin.env(), "first");
    let socket = plugin.env().paths.socket_dir();
    std::fs::rename(socket, socket.with_extension("original")).unwrap();
    std::fs::write(socket, "not a directory").unwrap();
    operation_error(
        &mut plugin,
        &wire,
        "Failed to delete dead sessions: failed to read ",
    );
    assert!(saved.exists());
}

// Keep the instruction queue under test control so no scheduled tick or
// permission wake can advance the guest between a call and its observation.
type Instructions = channels::Receiver<(PluginInstruction, yinz_types::diagnostics::ErrorContext)>;

fn controlled_env() -> (PluginEnv, Instructions) {
    let mut env = env();
    let (sender, receiver) = channels::unbounded();
    env.senders.to_plugin = Some(SenderWithContext::new(sender));
    (env, receiver)
}

fn grant_request(map: &PluginMap, running: &RunningPlugin, instructions: &Instructions) {
    let env = running.env();
    let (plugin, instance, client, permissions) = instructions
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            PluginInstruction::RequestPermissions {
                plugin_id,
                instance_id,
                client_id,
                permissions,
            } => Some((plugin_id, instance_id, client_id, permissions)),
            _ => None,
        })
        .expect("pending permission request");
    assert_eq!(
        (plugin, instance, client),
        (env.plugin_id, running.instance_id, env.client_id)
    );
    assert_eq!(permissions, [PermissionType::ReadFiles]);
    let target = map.permission_instance(plugin, instance).unwrap();
    assert_eq!(target.owner, client);
    let workers = target.workers.unwrap();
    assert_eq!(Some(workers.parent_generation), running.generation());
    let mut grants = target.host.permissions().unwrap_or_default();
    grants.extend(&permissions);
    target.host.set_permissions(grants);
    workers.permission_answer(
        &env.senders,
        plugin,
        target.owner,
        &permissions,
        PermissionStatus::Granted,
    );
}

pub(super) fn register_parent(steel: PluginProcess) -> (PluginMap, Arc<Mutex<RunningPlugin>>) {
    let mut map = PluginMap::default();
    let id = steel.env().plugin_id;
    let owner = steel.env().owner_client_id;
    let subscriptions = steel.env().subscriptions.clone();
    let running = Arc::new(Mutex::new(RunningPlugin::new(steel, 5, 40)));
    assert!(map
        .insert(id, owner, running.clone(), subscriptions)
        .is_none());
    (map, running)
}

#[test]
fn typed_permission_delivery_preserves_order_and_dirty() {
    let (env, instructions) = controlled_env();
    let steel = PluginProcess::new(
        r#"
        (yinz-declare-pane)
        (define trace "")
        (define pending #f)
        (define (wait dirty)
          (set! pending (yinz-wait-for-permissions '("ReadFiles")))
          (yinz-then pending (lambda (_)
            (set! trace (string-append trace "private"))
            (when dirty (yinz-request-render))))
          (void))
        (define (load _) (wait #f))
        (define (update event)
          (if (hash-contains? event "PermissionRequestResult")
              (begin
                (unless (yinz-pending? pending) (error "private answer came first"))
                (set! trace "ordinary-") #t)
              (begin (wait #t) #f)))
        (define (render rows cols) trace)"#,
        Path::new("test.scm"),
        env,
        Arc::default(),
    )
    .unwrap();
    let (map, parent) = register_parent(steel);
    let mut running = parent.lock().unwrap();
    running.load(&Default::default()).unwrap();
    assert!(running.plugin_tick().unwrap());
    assert!(!running.plugin_tick().unwrap());
    grant_request(&map, &running, &instructions);
    assert!(running
        .update(&Event::PermissionRequestResult(PermissionStatus::Granted))
        .unwrap());
    assert!(!running.plugin_tick().unwrap());
    assert_eq!(running.render(5, 40).unwrap(), b"ordinary-private");

    assert!(!running
        .update(&Event::CustomMessage("next".into(), String::new()))
        .unwrap());
    grant_request(&map, &running, &instructions);
    assert!(running.plugin_tick().unwrap());
    assert!(!running.plugin_tick().unwrap());
    assert_eq!(running.render(5, 40).unwrap(), b"ordinary-privateprivate");
    running.dispose();
}

#[test]
fn headless_private_permission_makes_selected_parent_ready_on_update() {
    use yinz_types::input::layout::{RunPlugin, RunPluginOrAlias};
    use yinz_types::web::{ApplicationPhase, SiteHandle};
    let verifier = crate::reply_verifier::direct().expect("direct web parent");
    let witness = verifier.witness();
    let (mut env, instructions) = controlled_env();
    env.surface = crate::plugin_panes::Surface::Headless;
    env.set_permissions([PermissionType::RunCommands].into());
    let id = env.plugin_id;
    let site = SiteHandle::default();
    let web = crate::web_host::WebHost::new(Some(site.clone()));
    web.configure(&yinz_bus::web::WebPluginParams {
        plugin: RunPluginOrAlias::RunPlugin(RunPlugin {
            location: env.plugin_config.location.clone(),
            ..Default::default()
        }),
        site: site.clone(),
        application: Default::default(),
    });
    web.reserve(id);
    let load = 392;
    web.begin_load(id, load);
    env.web = web.clone();
    let mut steel = PluginProcess::new(r#"
        (define pending #f)
        (define phase "waiting")
        (define (publish body)
          (yinz-command (hash "HttpPublish" (hash "path" "/" "content_type" "text/plain; charset=utf-8" "body" body))))
        (define (load _)
          (publish phase)
          (set! pending (yinz-wait-for-permissions '("ReadFiles")))
          (yinz-then pending (lambda (_)
            (unless (equal? phase "ordinary") (error "out of order or duplicate"))
            (set! phase "granted")
            (publish phase))))
        (define (update event)
          (unless (and (equal? (hash-ref event "PermissionRequestResult") "Granted")
                       (yinz-pending? pending)) (error "expected ordinary grant first"))
          (set! phase "ordinary") #f)"#, Path::new("test.scm"), env, Arc::default()).unwrap();
    assert!(!steel.pane_declared(&BTreeMap::new()).unwrap());
    let generation = steel.generation();
    let (map, parent) = register_parent(steel);
    let mut running = parent.lock().unwrap();
    assert!(!running.has_area());
    let check = |phase, body: &[u8]| {
        let status = web.status().unwrap();
        let selected = web.selected(id);
        let current = site.current().unwrap();
        assert_eq!(status.phase, phase);
        assert_eq!(status.ready(), phase == ApplicationPhase::Ready);
        assert_eq!(
            (
                status.target,
                status.load,
                status.generation,
                status.attempts
            ),
            (Some(id), Some(load), Some(generation), 1)
        );
        assert_eq!(selected, Some(generation));
        assert_eq!(
            (current.plugin_id, current.generation),
            (Some(id), generation)
        );
        assert_eq!(current.pages["/"].bytes.as_ref(), body);
    };
    running.load(&Default::default()).unwrap();
    check(ApplicationPhase::Loading, b"waiting");
    web.permissions_pending(id, load, &HashSet::from([generation]));
    check(ApplicationPhase::PermissionBlocked, b"waiting");
    grant_request(&map, &running, &instructions);
    web.permissions_pending(id, load, &HashSet::new());
    check(ApplicationPhase::Loading, b"waiting");
    // Watch only the new publication made by the private continuation.
    witness.watch(&[CommandType::HttpPublish]);
    let redraw = running
        .update(&Event::PermissionRequestResult(PermissionStatus::Granted))
        .unwrap();
    check(ApplicationPhase::Ready, b"granted");
    assert!(redraw);
    running.dispose();
    // The verifier owner collects enqueue events when it drains the fixture.
    drop(verifier);
    let report = witness.snapshot();
    report.direct_completed();
    let [published] = report.checked.as_slice() else {
        panic!("expected one grant publication: {report:?}");
    };
    let origin = &published.origin;
    assert_eq!(
        origin.callbacks,
        ["Update(PermissionRequestResult)", "Permission"]
    );
    let request = origin.request.as_ref().expect("private permission request");
    assert!(report.events.iter().any(|event| {
        matches!(event, crate::reply_verifier::Event::Enqueue(key, _) if key == request)
    }));
}

fn loaded_pane(env: PluginEnv, source: &str) -> RunningPlugin {
    let configuration = env.plugin_config.initial_userspace_configuration.clone();
    let mut steel = PluginProcess::new(source, Path::new("test.scm"), env, Arc::default()).unwrap();
    assert!(steel.pane_declared(configuration.inner()).unwrap());
    let mut running = RunningPlugin::new(steel, 5, 40);
    assert!(running.has_area());
    running.load(&configuration).unwrap();
    assert!(running.plugin_tick().unwrap());
    running
}

#[test]
fn palette_delivery_returns_render_once() {
    use yinz_bus::command_palette::Instruction;
    use yinz_types::command_palette::{Command, Context, Message, Reply, Scope};
    let mut env = env();
    env.set_permissions([PermissionType::ReadApplicationState].into());
    let (sender, screen) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(sender));
    let mut running = loaded_pane(
        env,
        r#"
        (yinz-declare-pane)
        (define marker "initial")
        (define (load _)
          (yinz-palette-register "fixture" "Fixture" (list
            (hash "id" "draw" "label" "Draw" "run" (lambda (_ context)
              (set! marker "palette") (yinz-request-render) (hash "type" "close")))))
          (void))
        (define (render rows cols) marker)"#,
    );
    let command = || {
        screen
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                ScreenInstruction::CommandPalette(Instruction::Command { command, .. }) => {
                    Some(command)
                },
                _ => None,
            })
            .expect("palette command")
    };
    let Command::Register {
        registration,
        static_actions: true,
        ..
    } = command()
    else {
        panic!("missing registration")
    };
    let mut scope = Scope {
        registration,
        opening: 1,
        view: 1,
        revision: 1,
    };
    let context = Context {
        client_id: running.env().client_id.get(),
        pane_id: PaneId::Plugin(running.env().plugin_id),
        tab_id: 1,
        current_project: None,
        timezone: None,
        viewport: None,
    };
    assert_eq!(running.render(5, 40).unwrap(), b"initial");
    assert!(!running.plugin_tick().unwrap());
    assert!(!running
        .plugin_palette(&Message::Discover {
            scope: scope.clone(),
            context: context.clone(),
            query: String::new(),
            source: None
        })
        .unwrap());
    let Command::Reply {
        scope: discovered,
        result: Ok(Reply::Actions { actions }),
    } = command()
    else {
        panic!("missing actions")
    };
    assert_eq!(discovered, scope);
    assert_eq!(actions.len(), 1);
    scope.revision += 1;
    assert!(!running.plugin_tick().unwrap());
    assert!(running
        .plugin_palette(&Message::Execute {
            scope: scope.clone(),
            context,
            handle: actions[0].handle.clone(),
            values: None
        })
        .unwrap());
    assert!(!running.plugin_tick().unwrap());
    assert_eq!(
        command(),
        Command::Reply {
            scope,
            result: Ok(Reply::Close)
        }
    );
    assert_eq!(running.render(5, 40).unwrap(), b"palette");
    running.dispose();
}

#[test]
fn web_delivery_returns_render_once() {
    use yinz_types::web::{WebAuth, WebMethod, WebReply, WebRequest};
    let verifier = crate::reply_verifier::direct().expect("direct web parent");
    let witness = verifier.witness();
    witness.watch(&[CommandType::HttpRespond]);
    let mut env = env();
    let id = env.plugin_id;
    let web = env.web.clone();
    web.set_target(Some(id));
    env.set_permissions([PermissionType::RunCommands].into());
    let mut running = loaded_pane(
        env,
        r#"
        (yinz-declare-pane)
        (define marker "initial")
        (yinz-web-route "GET" "/api/quiet" (lambda (_) (yinz-web-text "quiet")))
        (yinz-web-route "GET" "/api/draw" (lambda (_)
          (set! marker "web") (yinz-request-render) (yinz-web-text "draw")))
        (define (render rows cols) marker)"#,
    );
    let generation = running.generation().unwrap();
    assert_eq!(web.selected(id), Some(generation));
    assert_eq!(running.render(5, 40).unwrap(), b"initial");
    for (request_id, route, redraw) in [(1, "quiet", false), (2, "draw", true)] {
        let (slot, mut response) = yinz_bus::web::ReplySlot::new();
        web.admit(id, generation, request_id, slot).unwrap();
        let request = WebRequest {
            id: request_id,
            method: WebMethod::Get,
            path: format!("/api/{route}"),
            segments: vec!["api".into(), route.into()],
            query: vec![],
            headers: vec![],
            body: None,
            auth: WebAuth {
                session: "public".into(),
                label: "fixture".into(),
            },
            deadline_ms: 9_000_000_000_000,
        };
        let request = crate::web_requests::guest_request(
            &request,
            Some(running.env().client_id),
            &running.env().server_session,
        );
        assert!(!running.plugin_tick().unwrap());
        assert_eq!(running.plugin_web(request).unwrap(), redraw);
        assert!(!running.plugin_tick().unwrap());
        let WebReply::Response(reply) = response.try_recv().unwrap() else {
            panic!("missing HTTP reply")
        };
        assert_eq!(reply.status, 200);
        assert_eq!(reply.body, route);
    }
    assert_eq!(running.render(5, 40).unwrap(), b"web");
    running.dispose();
    drop(verifier);
    let report = witness.snapshot();
    report.direct_completed();
    assert_eq!(report.checked.len(), 2);
    for reply in &report.checked {
        assert_eq!(reply.origin.callbacks, ["Web"]);
        assert_eq!(reply.origin.site().generation, Some(generation));
    }
}

fn attachment(id: u32, generation: u8) -> crate::ClientId {
    crate::ClientId::for_attachment(
        id,
        yinz_types::render_negotiation::AttachmentGeneration([generation; 16]),
    )
}

#[test]
fn typed_retirement_respects_watch_and_attachment_reuse() {
    for explicit in [true, false] {
        let mut env = env();
        let old = attachment(2, 1);
        let new = attachment(2, 2);
        let session = env.senders.session.clone();
        session.register_attachment(env.client_id);
        session.register_attachment(old);
        let (sender, screen) = channels::unbounded();
        env.senders.to_screen = Some(SenderWithContext::new(sender));
        env.plugin_config
            .initial_userspace_configuration
            .insert("shared", "true");
        let mut plugin = PluginProcess::new(
            r#"
            (yinz-declare-pane)
            (define n 0)
            (define gate (yinz-deferred))
            (define late #f)
            (define (render rows cols)
              (set! n (+ n 1))
              (cond
                ((= n 1) (yinz-command (hash "ShowCursor" '(1 1))) "old")
                ((= n 2) (yinz-then gate (lambda (_)
                  (display "obsolete") (set! late #t) (error "retired frame failed"))))
                ((= n 3) (yinz-deferred))
                (else (yinz-resolve! gate #t)
                      (yinz-then "fresh" (lambda (text)
                        (unless late (error "missing retired callback"))
                        (yinz-command (hash "ShowCursor" '(3 1))) text)))))"#,
            Path::new("test.scm"),
            env,
            Arc::default(),
        )
        .unwrap();
        let cursors = || {
            screen
                .try_iter()
                .filter_map(|(message, _)| match message {
                    ScreenInstruction::ShowPluginCursor(_, client, position) => {
                        Some((client, position))
                    },
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        plugin.load(&BTreeMap::new(), true).unwrap();
        plugin.env_mut().client_id = old;
        assert_eq!(plugin.render(5, 40).unwrap(), b"old");
        session.retire_attachment(old);
        session.set_watched_source(Some(old));
        plugin.retire_render(old).unwrap();
        assert!(plugin.render_owners.contains(&old));
        assert_eq!(plugin.render(5, 40).unwrap(), b"old");
        assert_eq!(cursors(), [(old, Some((1, 1))), (old, Some((1, 1)))]);
        session.set_watched_source(None);
        plugin.env_mut().client_id = plugin.env().owner_client_id;
        assert!(plugin.render_owners.contains(&old));
        if explicit {
            plugin.retire_render(old).unwrap();
        } else {
            plugin.tick().unwrap();
        }
        assert!(!plugin.render_owners.contains(&old));
        // Probe the identical key. A different generation alone would hide a missed eviction.
        session.set_watched_source(Some(old));
        plugin.env_mut().client_id = old;
        assert!(plugin.render(5, 40).unwrap().is_empty());
        assert!(cursors().is_empty());
        session.set_watched_source(None);
        session.register_attachment(new);
        plugin.env_mut().client_id = new;
        assert_eq!(plugin.render(5, 40).unwrap(), b"fresh");
        assert_eq!(cursors(), [(new, Some((3, 1)))]);
        assert!(plugin.tick().unwrap());
        assert!(!plugin.tick().unwrap());
        plugin.dispose_with_cleanup(true);
    }
}

fn check_survivor_redraw(explicit: bool) {
    use crate::plugin_bridge::render_plugin_for_clients;
    for deferred in [true, false] {
        let (mut env, instructions) = controlled_env();
        let id = env.plugin_id;
        let survivor = attachment(1, 1);
        let departing = attachment(2, 2);
        env.client_id = survivor;
        env.owner_client_id = survivor;
        let session = env.senders.session.clone();
        session.register_attachment(survivor);
        session.register_attachment(departing);
        let (sender, screen) = channels::unbounded();
        env.senders.to_screen = Some(SenderWithContext::new(sender));
        let config = &mut env.plugin_config.initial_userspace_configuration;
        config.insert("shared", "true");
        config.insert("deferred", if deferred { "true" } else { "false" });
        assert!(env.plugin_config.is_shared());
        let mut running = loaded_pane(
            env,
            r#"
            (yinz-declare-pane)
            (define delayed #f)
            (define gate (yinz-deferred))
            (define started #f)
            (define departed #f)
            (define (load config) (set! delayed (equal? (hash-ref config "deferred") "true")))
            (define (render rows cols)
              (cond
                ((= 1 (hash-ref (yinz-command "GetPluginIds") "client_id"))
                 (cond ((not delayed) "quiet")
                       (started (error "settled frame was not cached"))
                       (else (set! started #t) (display "survivor")
                         (yinz-then gate (lambda (_)
                           (display "-late")
                           (yinz-command (hash "Subscribe" '("CustomMessage")))
                           "-done")))))
                (departed (yinz-deferred))
                (else (set! departed #t)
                      (when delayed (yinz-resolve! gate #t))
                      (yinz-command (hash "ShowCursor" '(1 1))) "departing")))"#,
        );
        let generation = running.generation().unwrap();
        assert!(!running.plugin_tick().unwrap());
        let assets = render_plugin_for_clients(id, &mut running, &[departing]).unwrap();
        assert_eq!(assets.len(), 2);
        assert_eq!(assets[0].client_id, survivor);
        assert_eq!(
            assets[0].bytes,
            if deferred { b"".as_slice() } else { b"quiet" }
        );
        assert_eq!(assets[1].client_id, departing);
        assert_eq!(assets[1].bytes, b"departing");
        let marker = instructions
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::PluginSubscribedToEvents(
                    plugin,
                    actor,
                    events,
                    _,
                    instance,
                    ..,
                ) if events.contains(&EventType::CustomMessage) => Some((plugin, actor, instance)),
                _ => None,
            });
        assert_eq!(
            marker,
            deferred.then_some((id, survivor, running.instance_id))
        );
        let cursor = || {
            screen
                .try_iter()
                .find_map(|(instruction, _)| match instruction {
                    ScreenInstruction::ShowPluginCursor(_, actor, position) => {
                        Some((actor, position))
                    },
                    _ => None,
                })
        };
        assert_eq!(cursor(), Some((departing, Some((1, 1)))));
        session.retire_attachment(departing);
        assert_eq!(session.watched_source(), None);
        assert!(!session.has_render_recipient(departing));
        assert!(session.has_render_recipient(survivor));
        running.env_mut().client_id = survivor;
        if explicit {
            running.retire_render(departing).unwrap();
        }
        // No draw or guest probe may consume the survivor's pending redraw.
        assert_eq!(running.plugin_tick().unwrap(), deferred);
        assert!(!running.plugin_tick().unwrap());
        let assets = render_plugin_for_clients(id, &mut running, &[departing]).unwrap();
        assert_eq!(assets.len(), 1);
        assert_eq!(assets[0].client_id, survivor);
        assert_eq!(
            assets[0].bytes,
            if deferred {
                b"survivor-late-done".as_slice()
            } else {
                b"quiet"
            }
        );
        if deferred {
            session.set_watched_source(Some(departing));
            let assets = render_plugin_for_clients(id, &mut running, &[]).unwrap();
            assert_eq!(assets.len(), 2);
            assert_eq!(assets[1].client_id, departing);
            assert!(assets[1].bytes.is_empty());
            assert_eq!(cursor(), None);
            session.set_watched_source(None);
        }
        assert_eq!(running.generation(), Some(generation));
        running.dispose();
    }
}

#[test]
fn explicit_retirement_preserves_survivor_redraw() {
    check_survivor_redraw(true);
}

#[test]
fn swept_retirement_preserves_survivor_redraw() {
    check_survivor_redraw(false);
}

#[test]
fn repl_tick_reports_failure_and_preserves_output() {
    use yinz_bus::ServerInstruction;
    let mut env = env();
    env.plugin_config = yinz_config::plugins::PluginConfig::from_run_plugin(
        &yinz_types::input::layout::RunPlugin {
            location: RunPluginLocation::Yinz(PluginTag::new("repl")),
            ..Default::default()
        },
    )
    .unwrap();
    let (sender, receiver) = channels::unbounded();
    env.senders.to_server = Some(SenderWithContext::new(sender));
    let mut plugin = PluginProcess::new(
        "",
        &yinz_steel_builtins::asset_dir().join("repl.scm"),
        env,
        Arc::default(),
    )
    .unwrap();
    let message = |pipe: &str, source: &str| {
        PipeMessage::new(
            PipeSource::Cli(pipe.into()),
            "__yinz_repl_eval",
            &Some(source.into()),
            &None,
            true,
        )
    };
    for suffix in ["(void)", r#"(error "eval failed")"#] {
        let source = format!(
            r#"(display "immediate")
            (%async-enqueue %async-client #f (lambda () (display " queued") (error "tick failed")))
            {suffix}"#
        );
        assert!(!plugin.pipe(&message("owner", &source)).unwrap());
        let ServerInstruction::CliPipeOutput(pipe, output) = receiver.try_recv().unwrap().0 else {
            panic!("missing REPL output")
        };
        assert_eq!(pipe, "owner");
        let reply: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(reply["output"], "immediate queued");
        assert!(
            reply["error"].as_str().unwrap().contains("tick failed"),
            "{reply}"
        );
        assert!(plugin
            .env()
            .input_pipes_to_unblock
            .lock()
            .unwrap()
            .remove("owner"));
    }
    assert!(plugin.pipe(&message("other", "1")).is_err());
    assert!(!plugin.pipe(&message("owner", "(+ 40 2)")).unwrap());
    let ServerInstruction::CliPipeOutput(pipe, output) = receiver.try_recv().unwrap().0 else {
        panic!("missing recovery")
    };
    assert_eq!(pipe, "owner");
    let reply: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(reply["values"], json!(["42"]));
    assert!(reply.get("error").is_none());
    assert!(plugin
        .env()
        .input_pipes_to_unblock
        .lock()
        .unwrap()
        .contains("owner"));
    plugin.dispose_with_cleanup(true);
}

#[test]
fn repl_reply_at_ipc_limit_and_one_over() {
    use yinz_ipc::ipc::{ServerToClientMsg, MAX_IPC_FRAME_LEN};
    for pipe in ["p", "a-longer-pipe-name"] {
        // Find the exact transport boundary independently of the REPL encoder.
        let mut low = MAX_IPC_FRAME_LEN - 128;
        let mut high = MAX_IPC_FRAME_LEN;
        while low + 1 < high {
            let n = (low + high) / 2;
            if ServerToClientMsg::cli_pipe_output(pipe.into(), "a".repeat(n)).is_ok() {
                low = n;
            } else {
                high = n;
            }
        }
        let mut reply = json!({"values":["42"],"output":"\0\n","error":"bad"});
        let remaining = low - reply.to_string().len();
        reply["output"] = Value::String(format!("\0\n{}", "x".repeat(remaining)));
        let exact = repl::encode_reply(pipe, &reply).unwrap();
        assert_eq!(exact.len(), low);
        assert!(serde_json::from_str::<Value>(&exact).unwrap() == reply);
        drop(exact);
        let Value::String(text) = &mut reply["output"] else {
            unreachable!()
        };
        text.push('x');
        let overflow = repl::encode_reply(pipe, &reply).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&overflow).unwrap(),
            json!({"values":[],"output":"","error":"REPL reply exceeds the 64 MiB IPC limit"})
        );
    }
    for key in ["values", "error"] {
        let text = "\0".repeat(MAX_IPC_FRAME_LEN / 6 + 1);
        let mut reply = json!({"values":[],"output":""});
        reply[key] = if key == "values" {
            Value::Array(vec![Value::String(text)])
        } else {
            Value::String(text)
        };
        assert!(repl::encode_reply("pipe", &reply)
            .unwrap()
            .contains("REPL reply exceeds"));
    }
}

/// Scoped to the canonical entry, including clones on the same executor.
pub(crate) mod describe_observation {
    use super::*;
    #[derive(Clone, Debug, PartialEq)]
    pub(crate) enum Event {
        Initialized,
        Describe(Value),
        Names,
        Invoke(String),
        CleanupAttempt(&'static str),
        Command(String),
        Finish(bool),
        Published,
        Inactive,
        Comparing(bool, bool),
        Matched,
        Registered,
        RegistrationSkipped,
        Interrupted,
        Disposed,
    }

    type Hook = Arc<dyn Fn(crate::ClientId, u64, bool, Event) + Send + Sync>;
    static HOOKS: std::sync::LazyLock<Mutex<HashMap<std::path::PathBuf, Hook>>> =
        std::sync::LazyLock::new(Mutex::default);

    pub(crate) struct Guard(std::path::PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            HOOKS.lock().unwrap().remove(&self.0);
        }
    }
    pub(crate) fn observe(
        path: &Path,
        hook: impl Fn(crate::ClientId, u64, bool, Event) + Send + Sync + 'static,
    ) -> Guard {
        assert!(HOOKS
            .lock()
            .unwrap()
            .insert(path.into(), Arc::new(hook))
            .is_none());
        Guard(path.into())
    }

    #[derive(Clone, Default)]
    pub(crate) struct Probe(Option<Arc<dyn Fn(Event) + Send + Sync>>);
    impl Probe {
        pub(crate) fn new(
            path: &Path,
            client: crate::ClientId,
            generation: u64,
            active: Arc<Mutex<bool>>,
        ) -> Self {
            let hook = HOOKS.lock().unwrap().get(path).cloned();
            Self(hook.map(|hook| {
                Arc::new(move |event| {
                    let running = *active.lock().unwrap();
                    hook(client, generation, running, event);
                }) as _
            }))
        }
        pub(crate) fn describe(&self, configuration: &Value) {
            if let Some(hook) = &self.0 {
                hook(Event::Describe(configuration.clone()));
            }
        }
        pub(crate) fn record(&self, event: Event) {
            if let Some(hook) = &self.0 {
                hook(event);
            }
        }
    }
}

pub(super) fn assert_sites(
    w: &crate::reply_verifier::Witness,
    env: &PluginEnv,
    actors: &[crate::ClientId],
) {
    let report = w.snapshot();
    assert_eq!(report.checked.len(), actors.len(), "{report:?}");
    for (check, actor) in report.checked.iter().zip(actors) {
        assert_eq!(
            check.origin.site(),
            &crate::reply_verifier::Site {
                actor: *actor,
                ..crate::reply_verifier::Site::new(env)
            }
        );
    }
}

#[test]
fn actor_call_host_pre_hook_actor() {
    let owner = crate::reply_verifier::direct().unwrap();
    let witness = owner.witness();
    witness.watch(&[CommandType::GetPluginIds]);
    let mut p = plugin(
        r#"
      (define original yinz-async-enter)
      (define gate #f)
      (define old #f)
      (define fail #f)
      (define (record) (yinz-command "GetPluginIds"))
      (define (wrapper actor)
        (set! yinz-async-enter original)
        (record)
        (set! gate (yinz-deferred))
        (yinz-then gate (lambda (_) (record)))
        (when fail (error "early failure"))
        (original old))
      (define (update event)
        (if old (record) (begin (set! old %async-actor) (set! yinz-async-enter wrapper))) #f)
      (define (pipe msg)
        (yinz-resolve! gate #t)
        (yinz-async-poll)
        (record)
        (set! fail #t)
        (set! yinz-async-enter wrapper)
        #f)"#,
    );
    let (a, b) = (attachment(2, 1), attachment(2, 2));
    p.env_mut().client_id = a;
    p.update(&Event::BeforeClose).unwrap();
    p.env_mut().client_id = b;
    p.update(&Event::BeforeClose).unwrap();
    p.env_mut().client_id = a;
    p.pipe(&PipeMessage::new(
        PipeSource::Keybind,
        "resume",
        &None,
        &None,
        false,
    ))
    .unwrap();
    assert_eq!(p.env().client_id, a);
    p.env_mut().client_id = b;
    assert!(p
        .update(&Event::BeforeClose)
        .unwrap_err()
        .to_string()
        .contains("early failure"));
    assert_eq!(p.env().client_id, b);
    assert_sites(&witness, p.env(), &[b, b, b, a, b]);
    p.dispose_with_cleanup(false);
}

#[test]
fn actor_call_deferred_reuse() {
    let owner = crate::reply_verifier::direct().unwrap();
    let w = owner.witness();
    w.watch(&[CommandType::GetPluginIds]);
    let mut p = plugin(
        r#"
      (define gate #f)
      (define (record) (yinz-command "GetPluginIds"))
      (define (update event)
        (if gate
            (begin (record) (yinz-resolve! gate #t) (yinz-async-poll) (record))
            (begin (set! gate (yinz-deferred)) (yinz-then gate (lambda (_) (record)))))
        #f)"#,
    );
    let (a, b) = (attachment(2, 1), attachment(2, 2));
    for client in [a, b] {
        p.env_mut().client_id = client;
        p.update(&Event::BeforeClose).unwrap();
        assert_eq!(p.env().client_id, client);
    }
    assert_sites(&w, p.env(), &[b, a, b]);
}

#[test]
fn actor_call_real_host_delivery() {
    let mut p = plugin(
        r#"
      (yinz-declare-pane)
      (define (load config) (void))
      (define (render rows columns) (hash-ref %async-actor "generation"))"#,
    );
    let (tx, _rx) = channels::unbounded();
    p.env_mut().senders.to_plugin = Some(SenderWithContext::new(tx));
    p.env_mut().client_id = attachment(2, 1);
    p.load(&Default::default(), true).unwrap();
    for client in [attachment(2, 1), attachment(2, 2), attachment(2, 1)] {
        p.env_mut().client_id = client;
        p.env().senders.session.register_attachment(client);
        assert_eq!(
            p.render(3, 80).unwrap(),
            actor_context(client).generation.unwrap().as_bytes()
        );
        assert_eq!(p.env().client_id, client);
    }
}

#[test]
fn actor_call_real_cleanup_cancel() {
    let owner = crate::reply_verifier::direct().unwrap();
    let w = owner.witness();
    w.watch(&[CommandType::GetPluginIds]);
    let mut p = plugin(
        r#"
      (define pending (yinz-deferred))
      (define count 0)
      (define (record) (yinz-command "GetPluginIds"))
      (define (unload) (record) pending)
      ;; During unload the SDK skips the ordinary update hook. Observe
      ;; the event before deferred callbacks switch to their saved origins.
      (define cache yinz-agent-cache-event)
      (set! yinz-agent-cache-event (lambda (event)
        (record)
        (set! count (+ count 1))
        (when (= count 3) (yinz-resolve! pending #t)) (cache event)))
      (define cancel yinz-async-cancel)
      (set! yinz-async-cancel (lambda () (record) (cancel)))"#,
    );
    let (tx, rx) = channels::unbounded();
    p.env_mut().senders.to_plugin = Some(SenderWithContext::new(tx));
    let u = attachment(2, 3);
    p.env_mut().client_id = u;
    let clients = [attachment(2, 1), crate::ClientId::new(7), attachment(2, 2)];
    for client in clients {
        p.env()
            .senders
            .send_plugin_event(
                p.env().plugin_id,
                client,
                Some(p.generation()),
                Event::BeforeClose,
            )
            .unwrap();
    }
    p.dispose_with_cleanup(true);
    assert_eq!(p.env().client_id, u);
    let owner_client = p.env().owner_client_id;
    assert_sites(
        &w,
        p.env(),
        &[
            owner_client,
            clients[0],
            clients[1],
            clients[2],
            owner_client,
        ],
    );
    let mut claimed = 0;
    for (instruction, _) in rx.try_iter() {
        if let PluginInstruction::PluginReply(_, _, _, _, reply) = instruction {
            assert!(reply.claim().is_none());
            claimed += 1;
        }
    }
    assert_eq!(claimed, 3);
}

#[test]
fn actor_call_pure_in_group() {
    let mut p = plugin(
        r#"
        (define (attempt . ignored) (yinz-command "GetPluginIds"))
        (set! yinz-async-retire attempt)
        (set! yinz-async-unloaded attempt)
        (define (update e) (attempt) #t)"#,
    );
    let client = p.env().client_id;
    p.with_runtime(true, |c| {
        assert!(c.update(json!("BeforeClose"))?.render_requested);
        for error in [
            c.retire_client(client).unwrap_err(),
            c.unload_status().unwrap_err(),
        ] {
            assert!(
                error.to_string().contains("host commands are unavailable"),
                "{error:#}"
            );
        }
        c.tick()?;
        Ok(())
    })
    .unwrap();
}

#[test]
fn actor_call_host_entry_failure() {
    let mut p = historical_plugin(
        r#"
      (yinz-declare-pane)
      (define polls 0)
      (define poll yinz-async-poll)
      (set! yinz-async-poll (lambda () (set! polls (+ polls 1)) (poll)))
      (define original yinz-async-enter)
      (define (arm)
        (set! yinz-async-enter (lambda (actor)
          (set! yinz-async-enter original)
          (display "early") (yinz-log "hook") (error "entry error"))) json-null)
      (define (render rows cols) (error "render body"))
      (arm)"#,
    );
    p.with_runtime(true, |c| {
        let error = c
            .evaluate("42", |_, _| panic!("entry failure polled"))
            .unwrap_err();
        assert!(error.to_string().contains("entry error"));
        assert_eq!(c.output, "early");
        assert_eq!(std::mem::take(&mut c.logs).finish(), "hook\n");
        assert_eq!(c.value("polls")?, 0);
        c.invoke("arm", vec![])?;
        Ok(())
    })
    .unwrap();
    p.with_runtime(true, |c| {
        c.output.push_str("prior");
        assert!(c
            .render(2, 10)
            .unwrap_err()
            .to_string()
            .contains("entry error"));
        assert_eq!(c.output, "priorearly");
        assert_eq!(std::mem::take(&mut c.logs).finish(), "hook\n");
        Ok(())
    })
    .unwrap();
    p.with_runtime(true, |c| {
        c.output.push_str("stale");
        assert!(c
            .render(2, 10)
            .unwrap_err()
            .to_string()
            .contains("render body"));
        assert!(c.output.is_empty());
        Ok(())
    })
    .unwrap();
    p.with_runtime(true, |c| {
        let (reply, _) = c.evaluate(r#"(error "eval body")"#, |g, e| g.acting(e).repl_poll())?;
        assert!(reply["error"].as_str().unwrap().contains("eval body"));
        assert_eq!(c.value("polls")?, 1);
        Ok(())
    })
    .unwrap();
}

#[test]
fn actor_call_stationary_cancellation() {
    let before = runtime_count();
    let cancel = Arc::new(AtomicBool::new(true));
    assert!(PluginProcess::new("", Path::new("test.scm"), env(), cancel).is_err());
    let mut p = plugin(r#"(define (unload) (yinz-command "GetPluginIds"))"#);
    p.client_cancel.store(true, Ordering::Release);
    p.dispose_with_cleanup(true);
    assert!(p.disposed && p.replies.is_none());
    assert!(p.env().issued_actors.is_empty());
    assert_eq!(runtime_count(), before);
}

#[test]
fn actor_call_repl_reply_budget() {
    use yinz_ipc::ipc::MAX_IPC_FRAME_LEN;
    let reply = json!({"values":["42"],"output":"\0\n","error":"bad"});
    let bytes = reply.to_string().len();
    for pipe in ["p", "a-longer-pipe-name"] {
        // Field 9 wraps two strings with one-byte tags. Near 64 MiB,
        // the output and enclosing message each need four varint bytes.
        let overhead = 1 + 4 + 1 + 1 + pipe.len() + 1 + 4;
        let padding = MAX_IPC_FRAME_LEN.checked_sub(bytes + overhead).unwrap();
        assert_eq!(bytes + padding + overhead, 64 * 1024 * 1024);
        assert!(bytes + padding + 1 + overhead > MAX_IPC_FRAME_LEN);
        assert_eq!(
            repl::encode_bounded(pipe, &reply, bytes).unwrap(),
            reply.to_string()
        );
        let fallback = repl::encode_bounded(pipe, &reply, bytes - 1).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&fallback).unwrap()["error"],
            "REPL reply exceeds the 64 MiB IPC limit"
        );
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn observe_frames(p: &PluginProcess) -> impl Fn() -> [Vec<Value>; 2] + use<> {
    RUNTIMES.with(|r| {
        observe_runtime_frames(
            r.borrow_mut()
                .get_mut(&p.generation())
                .unwrap()
                .test_runtime(),
        )
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn observe_runtime_frames(runtime: &mut Runtime) -> impl Fn() -> [Vec<Value>; 2] + use<> {
    let frames = Arc::new(Mutex::new([Vec::new(), Vec::new()]));
    let sink = frames.clone();
    runtime
        .trace_wire(move |write, b| sink.lock().unwrap()[usize::from(write)].extend_from_slice(b));
    move || {
        std::mem::take(&mut *frames.lock().unwrap()).map(|bytes| {
            let mut slice = bytes.as_slice();
            let mut decoded = vec![];
            while !slice.is_empty() {
                decoded.push(
                    yinz_plugin_protocol::v1::CODEC
                        .read_json(&mut slice)
                        .unwrap(),
                );
            }
            decoded
        })
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_strict_entry_overflow_skips_repl_poll() {
    use yinz_plugin_protocol::v1;
    let mut runtime = Runtime::reduced_test(false, |_, _, _| panic!(), |_| Ok(())).unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().canonicalize().unwrap().join("entry.scm");
    let location = RunPluginLocation::File(path.clone());
    let identity = yinz_steel::worker::Initialization {
        plugin: v1::Plugin {
            id: 1,
            generation: 7,
            location: location.clone(),
        },
        role: v1::Role::Parent,
        server: v1::ServerMetadata {
            binary: "yinz".into(),
            session: None,
            incarnation: None,
        },
    };
    // Both standalone results fit. Escaping the display alone costs 7740 bytes,
    // so the original error cannot share the 8192-byte public terminal.
    let source = r#"
        (set! yinz-async-enter (lambda (actor)
          (display (make-string 1290 (integer->char 0)))
          (yinz-log "entry")
          (error (make-string 512 #\x))))"#;
    let params = SourceParams {
        entry: path.clone(),
        repository_root: None,
        location,
    };
    runtime
        .initialize(identity, source, &path, params)
        .unwrap()
        .result
        .unwrap();
    let frames = observe_runtime_frames(&mut runtime);
    let environment = env();
    let client = environment.client_id;
    let mut env = Some(environment);
    let mut runtime = Client::steel(runtime);
    let mut callback = Callback::new(&mut runtime, Some(&mut env), Arc::default(), client);
    let error = callback
        .evaluate("42", |g, e| g.acting(e).repl_poll())
        .unwrap_err();
    assert_eq!(error.to_string(), v1::EVAL_LIMIT);
    assert_eq!(callback.output, "\0".repeat(1290));
    assert_eq!(std::mem::take(&mut callback.logs).finish(), "entry\n");
    let [read, write] = frames();
    assert_eq!((read.len(), write.len()), (1, 1));
    assert_eq!(
        write[0]["Call"]["operation"],
        json!({"Eval":{"source":"42"}})
    );
    assert_eq!(read[0]["Finished"]["error_detail"], "Entry");
    assert!(!callback.worker.steel().unwrap().failed());
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_plugin_ordinary_update_wire() {
    let mut p = plugin(r#"(define (update event) (display "once") (yinz-log "diagnostic") #t)"#);
    let who = attachment(7, 3);
    p.env_mut().client_id = who;
    let frames = observe_frames(&p);
    assert!(p.update(&Event::BeforeClose).unwrap());
    let [read, write] = frames();
    assert_eq!(
        write,
        [
            json!({"Call":{"exchange_id":3,"actor":actor_context(who),"generation":p.generation(),"operation":{"Update":{"event":"BeforeClose"}}}})
        ]
    );
    assert_eq!(
        read,
        [
            json!({"Finished":{"exchange_id":3,"value":{"Ok":"Unit"},"output":"once","diagnostics":"diagnostic\n","render_requested":true,"loaded":false}})
        ]
    );
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_caught_pure_denials_without_host_frames() {
    let mut p = plugin(
        r#"
        (define (caught)
          (equal? "host commands are unavailable during module initialization"
            (with-handler (lambda (e) (error-object-message e)) (yinz-command "GetPluginIds"))))
        (unless (caught) (error "source had authority"))
        (set! yinz-pane-declared? (lambda (cfg) (caught)))
        (set! yinz-worker-names (lambda () (if (caught) '() '("bad"))))"#,
    );
    let frames = observe_frames(&p);
    assert!(p.pane_declared(&Default::default()).unwrap());
    assert!(p.worker_names().unwrap().is_empty());
    let [read, write] = frames();
    assert_eq!((read.len(), write.len()), (2, 2));
    assert!(read.iter().all(|m| m.get("Finished").is_some()));
    assert_eq!(
        write[0]["Call"]["operation"],
        json!({"Describe":{"configuration":{}}})
    );
    assert_eq!(write[1]["Call"]["operation"], "DescribeNames");
    assert!(write.iter().all(|m| m["Call"]["actor"].is_null()));
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_missing_capabilities_and_pending_requests() {
    let mut p = plugin("(void)");
    p.env_mut().runner.as_mut().unwrap().capabilities.clear();
    let frames = observe_frames(&p);
    let msg = PipeMessage::new(PipeSource::Keybind, "ordinary", &None, &None, false);
    for (cap, error) in [
        ("render", p.render(4, 10).unwrap_err()),
        ("pipe", p.pipe(&msg).unwrap_err()),
        (
            "palette",
            p.palette(&yinz_types::command_palette::Message::Disconnect)
                .unwrap_err(),
        ),
        ("web", p.web(json!({})).unwrap_err()),
        ("eval", p.env().require_capability("eval").unwrap_err()),
        (
            "workers",
            p.env().require_capability("workers").unwrap_err(),
        ),
    ] {
        let text = format!("{error:#}");
        assert!(
            text.contains("plugin") && text.contains("steel") && text.contains(cap),
            "{text}"
        );
    }
    assert!(p.env().web_pending.lock().unwrap().is_empty());
    assert!(frames().iter().all(Vec::is_empty));
    assert!(p.env().issued_actors.is_empty());
}

#[test]
fn v1_prepublication_cancellation_and_worker_failure() {
    let before = runtime_count();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("pre.scm");
    let cancel = Arc::new(AtomicBool::new(false));
    let tripped = cancel.clone();
    let _watch = source_observation::observe(&path, move |_, phase| {
        assert!(matches!(phase, source_observation::Phase::Ready(_)));
        tripped.store(true, Ordering::Release);
    });
    let error = PluginProcess::new("(error \"entered\")", &path, env(), cancel)
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains(CANCELLED_BY_HOST));
    let error = PluginProcess::with_generation(
        crate::steel::spec("(error \"task failed\")".into(), Path::new("test.scm")),
        env(),
        Arc::default(),
        next_generation().unwrap(),
        Some("task"),
    )
    .err()
    .unwrap();
    assert!(format!("{error:#}").contains("task failed"));
    assert_eq!(runtime_count(), before);
}

#[test]
fn v1_parent_generation_and_web_readiness() {
    let e = env();
    let web = e.web.clone();
    let id = e.plugin_id;
    web.set_target(Some(id));
    let mut p = PluginProcess::new(
        "(define (load cfg) (void))",
        Path::new("test.scm"),
        e,
        Arc::default(),
    )
    .unwrap();
    let g = p.generation();
    assert_eq!(web.selected(id), Some(g));
    let mut child = env();
    child.web = web.clone();
    child.workers = p.env().workers.clone();
    let mut w = PluginProcess::with_generation(
        crate::steel::spec(
            r#"(yinz-register-workers (hash "task" (lambda (a b) #f)))"#.into(),
            Path::new("test.scm"),
        ),
        child,
        Arc::default(),
        next_generation().unwrap(),
        Some("task"),
    )
    .unwrap();
    assert_ne!(w.generation(), g);
    w.dispose_with_cleanup(false);
    assert_eq!(web.selected(id), Some(g));
    web.loaded(id, w.generation());
    let (tx, _rx) = channels::unbounded();
    p.env_mut().senders.to_plugin = Some(SenderWithContext::new(tx));
    p.load(&Default::default(), false).unwrap();
    assert_eq!(web.selected(id), Some(g));
    p.dispose_with_cleanup(false);
    assert_eq!(web.selected(id), None);
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_grouped_actor_cleanup_and_stale_generations() {
    let mut p = plugin("(define (unload) (void))");
    let a = attachment(2, 1);
    p.env_mut().client_id = a;
    let frames = observe_frames(&p);
    p.with_runtime(true, |c| {
        c.unload()?;
        c.unload_status()?;
        c.cancel()?;
        Ok(())
    })
    .unwrap();
    let [read, write] = frames();
    assert_eq!((read.len(), write.len()), (3, 3));
    for (i, op) in ["Unload", "UnloadStatus", "Cancel"].into_iter().enumerate() {
        let c = &write[i]["Call"];
        assert_eq!(c["operation"], op);
        assert_eq!(c["generation"], p.generation());
        assert_eq!(
            c["actor"],
            if i == 1 {
                Value::Null
            } else {
                json!(actor_context(a))
            }
        );
        assert_eq!(
            c["group"],
            if i == 0 {
                Value::Null
            } else {
                json!("continue")
            }
        );
    }
    assert_eq!(write[2]["Call"]["entry"], "restore");
    let g = p.generation();
    dispose_generation(g + 1);
    p.dispose_with_cleanup(false);
    assert!(!p.update(&Event::BeforeClose).unwrap());
    assert!(frames().iter().all(Vec::is_empty));
}

#[test]
fn v1_guest_context_to_issued_dispatch() {
    let owner = crate::reply_verifier::direct().unwrap();
    let w = owner.witness();
    w.watch(&[CommandType::GetPluginIds]);
    let mut p = plugin(r#"(define (update event) (yinz-command "GetPluginIds") #f)"#);
    let a = attachment(2, 1);
    let b = attachment(2, 2);
    p.env_mut().client_id = a;
    p.update(&Event::BeforeClose).unwrap();
    p.env_mut().client_id = b;
    assert!(dispatch(
        p.env_mut(),
        Some(actor_context(b)),
        None,
        json!("GetPluginIds")
    )
    .unwrap_err()
    .to_string()
    .contains("unknown Steel acting attachment"));
    dispatch(
        p.env_mut(),
        Some(actor_context(a)),
        None,
        json!("GetPluginIds"),
    )
    .unwrap();
    assert_eq!(p.env().client_id, b);
    assert_sites(&w, p.env(), &[a, a]);
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_repl_and_web_capture_boundaries() {
    let mut p =
        plugin(r#"(set! yinz-web-dispatch (lambda (r) (display "web") (yinz-log "message") #f))"#);
    let frames = observe_frames(&p);
    for (s, fail) in [
        (r#"(begin (display "ok") 42)"#, false),
        (r#"(begin (display "ok") (error "bad"))"#, true),
    ] {
        let reply = p
            .with_runtime(true, |c| {
                c.evaluate(s, |worker, entry| worker.acting(entry).repl_poll())
                    .map(|r| r.0)
            })
            .unwrap();
        assert_eq!(reply["output"], "ok");
        assert_eq!(reply.get("error").is_some(), fail);
        let [read, write] = frames();
        assert_eq!((read.len(), write.len()), (2, 2));
        assert_eq!(write[1]["Call"]["entry"], "restore");
        assert_eq!(write[1]["Call"]["group"], "reset_display");
    }
    p.web(json!({})).unwrap();
    let [read, write] = frames();
    assert_eq!(write[0]["Call"]["operation"], json!({"Web":{"request":{}}}));
    assert_eq!(read[0]["Finished"]["output"], "web");
    assert_eq!(read[0]["Finished"]["diagnostics"], "message\n");
}

/// A single ordered trace per stationary entry. Neither the hooks nor the
/// recorded identities keep the entry or its publication lease alive.
pub(crate) mod preparation_observation {
    use super::*;
    use crate::plugin_panes::Surface;
    use crate::runner::PreparedEntry;
    use crate::{ClientId, PluginId};
    use std::{
        fs::File,
        path::PathBuf,
        sync::{LazyLock, Weak},
    };
    use yinz_bus::plugins::PluginInstanceId;
    use yinz_test_support::Watched;

    #[derive(Debug)]
    pub(crate) struct Allocation<T: ?Sized>(Weak<T>);
    impl<T: ?Sized> Allocation<T> {
        pub fn of(value: &Arc<T>) -> Self {
            Self(Arc::downgrade(value))
        }
        pub fn expired(&self) -> bool {
            self.0.upgrade().is_none()
        }
    }
    impl<T: ?Sized> Clone for Allocation<T> {
        fn clone(&self) -> Self {
            Self(self.0.clone())
        }
    }
    impl<T: ?Sized> PartialEq for Allocation<T> {
        fn eq(&self, other: &Self) -> bool {
            self.0.ptr_eq(&other.0)
        }
    }

    #[derive(Clone, Debug, PartialEq)]
    pub(crate) struct Input {
        pub path: PathBuf,
        pub source: Option<Allocation<str>>,
        pub guard: Option<Allocation<File>>,
    }
    impl Input {
        pub fn selected(entry: &crate::runner::Entry) -> Self {
            Self {
                path: entry.path.clone(),
                source: entry.source.as_ref().map(Allocation::of),
                guard: entry.guard.as_ref().map(Allocation::of),
            }
        }
        pub fn prepared(entry: &PreparedEntry) -> Self {
            Self {
                path: entry.path.clone(),
                source: entry.source.as_ref().map(Allocation::of),
                guard: entry.guard.as_ref().map(Allocation::of),
            }
        }
    }

    #[derive(Clone, Debug, PartialEq)]
    pub(crate) struct ProcessId {
        pub plugin: PluginId,
        pub client: ClientId,
        pub instance: PluginInstanceId,
        pub generation: u64,
        pub path: Option<PathBuf>,
    }
    impl ProcessId {
        pub fn new(env: &PluginEnv, generation: u64) -> Self {
            Self {
                plugin: env.plugin_id,
                client: env.client_id,
                instance: env.instance_id,
                generation,
                path: env.resolved_source_path.clone(),
            }
        }
    }

    pub(crate) type Stamp = Option<(Option<usize>, Allocation<str>)>;
    pub(crate) fn stamp(recipe: &Recipe) -> Stamp {
        let Recipe::Steel(spec) = recipe else {
            return None;
        };
        let (serial, source) = spec.observation();
        Some((serial, Allocation(source)))
    }

    #[derive(Clone, Debug, PartialEq)]
    pub(crate) enum Event {
        Read(usize, ThreadId),
        Resolved,
        Selected(usize, Input),
        Prepare(Input, bool, ThreadId),
        Prepared(
            Input,
            Option<yinz_types::pane_declaration::PaneDeclaration>,
            bool,
        ),
        Enqueue(Option<(Option<bool>, Option<Surface>, bool)>, Vec<PluginId>),
        Loader {
            plugin: PluginId,
            client: ClientId,
            ticket: Option<u64>,
            scanned: Option<bool>,
            prefetch: Option<Input>,
            thread: ThreadId,
        },
        Factory(usize, Input),
        Consume(ProcessId, v::Role, PathBuf, Stamp),
        Evaluated(u64),
        Host(ClientId, u64, describe_observation::Event),
        Call(u64, &'static str),
        Confirm(ProcessId, BTreeMap<String, String>),
        Confirmed(ProcessId, bool),
        Capability(u64, &'static str),
        Discover(ProcessId, Input),
        Names(ProcessId, Input, Vec<String>, Vec<String>),
        Spawn(ProcessId, u64, String, Stamp, Option<Allocation<File>>),
        Released(u64),
        Bound(u64, String),
    }

    pub(crate) type Trace = Watched<Vec<Event>>;
    static TRACES: LazyLock<Mutex<HashMap<PathBuf, Trace>>> = LazyLock::new(Mutex::default);
    pub(crate) struct Guard(PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            TRACES.lock().unwrap().remove(&self.0);
        }
    }
    pub(crate) fn observe(path: &Path, trace: Trace) -> Guard {
        assert!(TRACES.lock().unwrap().insert(path.into(), trace).is_none());
        Guard(path.into())
    }
    pub(crate) fn record(path: &Path, event: impl FnOnce() -> Event) {
        let trace = TRACES.lock().unwrap().get(path).cloned();
        if let Some(trace) = trace {
            trace.lock().push(event());
        }
    }
    pub(crate) fn resolved(path: &Path) {
        record(path, || Event::Resolved);
    }
    pub(crate) fn capability(process: &PluginProcess, name: &'static str) {
        if let Some(path) = &process.env().resolved_source_path {
            record(path, || Event::Capability(process.generation(), name));
        }
    }
}

#[test]
fn builtin_sdk_pane_policy() {
    use crate::{builtin_sdk::Sdk, runner::Runner};

    let root = tempfile::tempdir().unwrap();
    let entry = root.path().join("source-free");
    let mut spec = super::peer::spec(&entry, "manifest-logs");
    let Recipe::Command { payload, .. } = &mut spec.recipe else {
        unreachable!()
    };
    payload.runner = Value::Null;
    let mut env = env();
    env.plugin_config.location = RunPluginLocation::File(root.path().join("plugin.kdl"));
    let mut process = PluginProcess::start(spec, env, Arc::default()).unwrap();
    for pane in [
        PaneDeclaration::Always,
        PaneDeclaration::None,
        expected_builtin_pane("new-agent"),
    ] {
        let sdk = Sdk {
            tag: "unused-fixture",
            pane: pane.clone(),
        };
        let input = sdk
            .read_entry(&process.env().plugin_config, [None, None], root.path())
            .unwrap();
        assert!(!input.path.exists() && input.source.is_none());
        assert_eq!(
            sdk.prepare(input, false).unwrap().declaration,
            Some(pane.clone())
        );
        for (value, conditional) in [(None, true), (Some("true"), false), (Some("false"), true)] {
            let config = value
                .into_iter()
                .map(|value| ("duplicate_focused".into(), value.into()))
                .collect();
            let expected = match pane {
                PaneDeclaration::Always => true,
                PaneDeclaration::None => false,
                PaneDeclaration::Unless { .. } => conditional,
            };
            assert_eq!(sdk.pane_declared(&mut process, &config).unwrap(), expected);
        }
    }
    process.dispose_with_cleanup(false);
}

#[test]
fn builtin_permission_cancellation_preserves_detached_owner_wait_in_same_drain() {
    use yinz_bus::ServerInstruction;

    let (mut env, _instructions) = controlled_env();
    let owner = attachment(1, 1);
    env.client_id = owner;
    env.owner_client_id = owner;
    env.surface = crate::plugin_panes::Surface::Headless;
    env.plugin_config.location =
        RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("new-agent"));
    let session = env.senders.session.clone();
    session.register_attachment(owner);
    let (server_tx, server) = channels::unbounded();
    env.senders.to_server = Some(SenderWithContext::new(server_tx));
    let root = tempfile::tempdir().unwrap();
    let spec = RunnerSpec {
        path: root.path().join("sdk"),
        label: "sdk-permission-fixture".into(),
        reserved_pipe: None,
        required: &[],
        recipe: Recipe::Command {
            server_environment: std::env::vars_os,
            env: Default::default(),
            program: std::env::var_os("YINZ_TEST_SDK_RUNNER").unwrap().into(),
            args: vec!["deferred".into()],
            payload: yinz_steel::runner_client::Payload {
                root: root.path().canonicalize().unwrap(),
                entry: None,
                runner: v::BUILTIN_PERMISSION_CANCELLATION.into(),
            },
        },
    };
    let mut process = PluginProcess::start(spec, env, Arc::default()).unwrap();
    process.env_mut().builtin_sdk = true;
    process.load(&BTreeMap::new(), false).unwrap();
    let stale = Event::CustomMessage("permission".into(), "stale".into());
    process
        .with_runtime(true, |callback| {
            session.retire_attachment(owner);
            callback.update(crate::event::event_to_json(&stale)?)?;
            Ok(())
        })
        .unwrap();
    process
        .update(&Event::CustomMessage(
            "permission".into(),
            "detached".into(),
        ))
        .unwrap();
    assert!(server.is_empty());
    process.tick().unwrap();
    let (ServerInstruction::CliPipeOutput(pipe, output), _) = server.try_recv().unwrap() else {
        panic!("expected the detached owner's permission continuation");
    };
    assert_eq!((pipe.as_str(), output.as_str()), ("permission", "detached"));
    assert!(server.is_empty());
    process.dispose_with_cleanup(false);
}

#[test]
fn builtin_sdk_host_authority() {
    use yinz_types::data::Mouse;
    use yinz_types::keys::{BareKey, KeyWithModifier};

    let (mut env, instructions) = controlled_env();
    let owner = attachment(1, 1);
    let peer = attachment(2, 1);
    env.client_id = owner;
    env.owner_client_id = owner;
    let session = env.senders.session.clone();
    session.register_attachment(owner);
    session.register_attachment(peer);
    let (screen_tx, screen) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(screen_tx));
    let mut process = PluginProcess::new(
        r#"
        (yinz-declare-pane)
        (define count 0)
        (define (update event)
          (when (or (equal? event "InputReceived")
                    (hash-contains? event "CustomMessage")
                    (hash-contains? event "Key")
                    (hash-contains? event "Mouse")
                    (hash-contains? event "ModeUpdate"))
            (yinz-then (yinz-wait-for-permissions '("RunCommands"))
              (lambda (_) (set! count (+ 1 count))))) #f)
        (define (render rows cols) (number->string count))
        "#,
        Path::new("test.scm"),
        env,
        Arc::default(),
    )
    .unwrap();
    let rename = PluginCommand::RenamePluginPane(process.env().plugin_id, "allowed".into());
    process
        .env_mut()
        .set_permissions([PermissionType::ChangeApplicationState].into());
    process.label = "builtin-sdk".into();
    let grant = PluginCommand::GrantPluginPermissions {
        plugin_url: "yinz:new-agent".into(),
        permissions: vec![PermissionType::RunCommands],
    };
    assert_eq!(
        check_command_permission(process.env(), &grant).0,
        PermissionStatus::Granted
    );
    let error = crate::yinz_exports::run_plugin_command(process.env_mut(), grant).unwrap_err();
    assert!(error.to_string().contains("builtin"));
    process.env_mut().plugin_config.location =
        RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("new-agent"));
    process.env_mut().builtin_sdk = true;
    process.env_mut().surface = crate::plugin_panes::Surface::Headless;
    let error = crate::yinz_exports::run_plugin_command(process.env_mut(), rename).unwrap_err();
    assert!(error.to_string().contains("declares no pane"));
    assert!(!error.to_string().contains("yinz-declare-pane"));
    assert!(screen.is_empty());

    process.load(&BTreeMap::new(), true).unwrap();
    instructions.try_iter().for_each(drop);
    process.env_mut().client_id = peer;
    let request = Event::CustomMessage("request".into(), String::new());
    process.update(&request).unwrap();
    session.retire_attachment(peer);
    session.register_attachment(attachment(2, 2));
    process.env_mut().client_id = owner;
    process
        .update(&Event::PermissionRequestResult(PermissionStatus::Granted))
        .unwrap();
    assert_eq!(process.render(1, 5).unwrap(), b"0");
    process.update(&request).unwrap();
    process.tick().unwrap();
    assert_eq!(process.render(1, 5).unwrap(), b"1");
    let instructions: Vec<_> = instructions
        .try_iter()
        .map(|(instruction, _)| instruction)
        .collect();
    assert_eq!(
        instructions
            .iter()
            .filter(|instruction| matches!(instruction, PluginInstruction::PluginTick(..)))
            .count(),
        2
    );
    assert!(!instructions
        .iter()
        .any(|instruction| matches!(instruction, PluginInstruction::RequestPermissions { .. })));
    let rendered_peer = attachment(2, 2);
    process.env_mut().client_id = rendered_peer;
    process.render(1, 5).unwrap();
    process.update(&request).unwrap();
    session.retire_attachment(rendered_peer);
    process.env_mut().client_id = owner;
    process.retire_render(rendered_peer).unwrap();
    process.tick().unwrap();
    assert!(process.permission_completions().unwrap().is_empty());
    assert_eq!(process.render(1, 5).unwrap(), b"1");

    let terminal_input = [
        Event::Key(KeyWithModifier::new(BareKey::Char('a'))),
        Event::Mouse(Mouse::LeftClick(0, 0)),
        Event::InputReceived,
        Event::ModeUpdate(Default::default()),
    ];
    for event in &terminal_input {
        process.update(event).unwrap();
        let live = process.permission_completions().unwrap();
        assert_eq!(live.len(), 1, "{event:?}");
        assert!(!live[0].request.detached_owner, "{event:?}");
    }

    // The same owner remains on the map after the last attachment leaves.
    // Its in-flight callback must keep its original admission.
    let host = process.host.clone();
    process
        .with_runtime(true, |callback| {
            callback.selected(owner, true, |_, _| {
                session.retire_attachment(owner);
                let mut host = host.lock().unwrap();
                let request =
                    PluginCommand::RequestPluginPermissions(vec![PermissionType::RunCommands]);
                dispatch(
                    host.as_mut().unwrap(),
                    Some(actor_context(owner)),
                    Some("held".into()),
                    yinz_plugin_protocol::encode_command(request).unwrap(),
                )
                .unwrap();
                Ok(())
            })
        })
        .unwrap();
    let held = process.permission_completions().unwrap();
    assert_eq!(held.len(), 1);
    assert!(!held[0].request.detached_owner);
    assert_eq!(held[0].request.client, owner);

    // Enter at the runtime boundary with the actor already selected by the bridge.
    for event in &terminal_input {
        process.update(event).unwrap();
        assert!(
            process.permission_completions().unwrap().is_empty(),
            "{event:?}"
        );
    }
    process.update(&request).unwrap();
    let detached = process.permission_completions().unwrap();
    assert_eq!(detached.len(), 1);
    assert!(detached[0].request.detached_owner);
    process.dispose_with_cleanup(false);
}
