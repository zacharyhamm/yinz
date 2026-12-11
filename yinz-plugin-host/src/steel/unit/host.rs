use super::*;
use crate::plugin_map::{PluginMap, RunningPlugin};
use crate::test_env::test_env;
use serde_json::json;
use std::collections::HashSet;
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_steel::manifest::{pane_declaration, PaneDeclaration};
use yinz_types::data::{EventType, PermissionType, PipeSource};
use yinz_types::input::layout::RunPluginLocation;

fn plugin(source: &str) -> SteelPlugin {
    SteelPlugin::new(source, Path::new("test.scm"), env(), Arc::default()).unwrap()
}

fn env() -> PluginEnv {
    let mut env = test_env();
    env.plugin_config.path = "test.scm".into();
    env.plugin_config.location = RunPluginLocation::File("test.scm".into());
    env
}

#[test]
fn lifecycle_uses_shared_subscriptions_commands_and_replies() {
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
        let prepare = |plugin: &mut SteelPlugin, client| {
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
    let result = SteelPlugin::new(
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
    let mut plugin = SteelPlugin::new(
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
    assert!(dispatch(&mut env, json!({"Subscribe": ["NotAnEvent"]})).is_err());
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
    let result = dispatch(&mut env, json!("ListNotifications"));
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
        let mut plugin = SteelPlugin::new(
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
        checked, 18,
        "every fixture and example entry file was classified"
    );
}

#[test]
fn callback_context_preserves_and_restores_the_acting_client() {
    let mut env = env();
    let original = env.client_id;
    let reply = dispatch(
        &mut env,
        json!({"__yinz_runtime": {
            "client": 9, "command": "GetPluginIds", "permission_id": null
        }}),
    )
    .unwrap();
    assert_eq!(reply["client_id"], 9);
    assert_eq!(env.client_id, original);
    assert!(dispatch(
        &mut env,
        json!({"__yinz_runtime": {
            "client": 9, "command": {"Subscribe": ["invalid"]}, "permission_id": null
        }})
    )
    .is_err());
    assert_eq!(env.client_id, original);
}

#[test]
fn session_repl_keeps_definitions_and_rejects_non_cli_evaluation() {
    use yinz_bus::ServerInstruction;
    let mut env = env();
    env.plugin_config = yinz_config::plugins::PluginConfig::from_run_plugin(
        &yinz_types::input::layout::RunPlugin {
            location: RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("repl")),
            ..Default::default()
        },
    )
    .unwrap();
    let (sender, receiver) = channels::unbounded();
    env.senders.to_server = Some(SenderWithContext::new(sender));
    let mut plugin = SteelPlugin::new(
        "",
        &yinz_steel_builtins::asset_dir().join("repl.scm"),
        env,
        Arc::default(),
    )
    .unwrap();
    let evaluate = |plugin: &mut SteelPlugin, source: &str| {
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
    };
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
    let mut plugin = SteelPlugin::new(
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
        .send_to_plugin(PluginInstruction::for_plugin_event(
            id,
            client,
            Some(generation),
            Event::RunCommandResult(Some(0), vec![], vec![], context),
        ))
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
    let mut plugin = SteelPlugin::new(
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
            .send_to_plugin(PluginInstruction::for_plugin_event(
                id,
                client,
                Some(generation),
                Event::RunCommandResult(Some(0), stdout, stderr, context),
            ))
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
    let mut plugin = plugin(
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
        .with_runtime(false, |runtime| runtime.take_logs())
        .unwrap()
        .is_empty());
    plugin.dispose_with_cleanup(true);
}

#[test]
fn steel_load_schedules_its_initial_render_while_permissions_are_unanswered() {
    let (sender, receiver) = channels::unbounded();
    let mut env = env();
    env.senders.to_plugin = Some(SenderWithContext::new(sender));
    let mut plugin = SteelPlugin::new(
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
            json!({"__yinz_runtime": {
                "client": 9, "command": "GetCellPixelSize", "permission_id": null
            }}),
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
    let (to_screen, screen) = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(to_screen));
    let mut plugin = SteelPlugin::new(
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
    let mut plugin = SteelPlugin::new(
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
    let outcome = |plugin: &mut SteelPlugin| -> serde_json::Value {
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
            .args(["--exact", "steel::tests::client_timezone_real_dispatch_selects_actor_and_preserves_server_local_offset", "--nocapture"])
            .env(CHILD, "1").env("TZ", "UTC").output().unwrap();
        assert!(output.status.success(), "{output:?}");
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
            json!({"__yinz_runtime":{"client":9,"command":command,"permission_id":null}}),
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
        assert_eq!(dispatch(&mut env, query.clone()).unwrap(), cwd);
        assert_eq!(dispatch(&mut env, query).unwrap_err().to_string(), "gone");
        assert_eq!(
            dispatch(&mut env, json!("GetPluginIds")).unwrap(),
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
fn command_outcome_plugin(command: &str, permission: PermissionType) -> SteelPlugin {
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
    let mut plugin = SteelPlugin::new(&source, Path::new("test.scm"), env, Arc::default()).unwrap();
    plugin.load(&BTreeMap::new(), true).unwrap();
    plugin
}

fn next_command_outcome(plugin: &mut SteelPlugin) -> serde_json::Value {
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
    let wire = json!({"__yinz_runtime":{
        "client":9,"generation":generation,"command":{"Write":{"$yinz-bytes":"!"}},
        "permission_id":null
    }});
    env.cancel.store(true, Ordering::Release);

    let mut malformed = wire.clone();
    malformed["extra"] = Value::Null;
    assert_eq!(
        dispatch(&mut env, malformed).unwrap_err().to_string(),
        "invalid Steel command envelope"
    );
    assert!(!env.cancel_tripped.load(Ordering::Acquire));
    assert_eq!(env.client_id, original);

    assert_eq!(
        dispatch(&mut env, wire.clone()).unwrap_err().to_string(),
        "unknown Steel acting attachment"
    );
    assert!(!env.cancel_tripped.load(Ordering::Acquire));
    assert_eq!(env.client_id, original);

    env.issued_actors.insert(actor);
    assert_eq!(
        dispatch(&mut env, wire.clone()).unwrap_err().to_string(),
        CANCELLED_BY_HOST
    );
    assert!(env.cancel_tripped.load(Ordering::Acquire));
    assert_eq!(env.client_id, original);

    let mut uncancelled = self::env();
    uncancelled.issued_actors.insert(actor);
    let original = uncancelled.client_id;
    let error = dispatch(&mut uncancelled, wire).unwrap_err();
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
    let call =
        |env: &mut PluginEnv, cmd: PluginCommand| dispatch(env, serde_json::to_value(cmd).unwrap());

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
