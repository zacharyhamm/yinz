use super::*;

const PERMISSIONS_PLUGIN: &str = r#"
(yinz-declare-pane)
(define settled '())
(define observed #f)
(define (record name suffix) (set! settled (append settled (list (string-append name ":" suffix)))))
(define (request name permission)
  (yinz-catch
    (yinz-then (yinz-wait-for-permissions (list permission))
      (lambda (_) (record name "granted")))
    (lambda (failure) (record name (trim failure)))))
(define (load configuration)
  (unless (equal? (yinz-instance-id) "test") (error "mock instance ID must be test"))
  (when (equal? (hash-ref configuration "mode") "errors") (request "immediate" "WriteFiles"))
  (request "first" "ReadApplicationState")
  (when (equal? (hash-ref configuration "mode") "errors") (request "queued" "RunCommands"))
  (request "last" "ChangeApplicationState"))
(define (update event)
  (when (and (hash? event) (hash-contains? event "PermissionRequestResult") (not observed))
    (set! observed #t) (request "observer" "OpenFiles")) #f)
(define (render rows cols) (string-join settled ","))
"#;

fn permission_cases(source: &str) {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("permissions.scm"), PERMISSIONS_PLUGIN).unwrap();
    let entry = root.path().join("permissions.test.scm");
    std::fs::write(&entry, source).unwrap();
    let report = run(
        crate::testing::fixture_data().path(),
        &entry,
        &Default::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
}

#[test]
fn scheme_installed_callback_mocks_preserve_permission_fifo_grants_and_observer_ownership() {
    permission_cases(
        r#"
(test "FIFO permission answers" (lambda ()
  (define dispatched '())
  (test-load-plugin "./permissions.scm" (hash "configuration" (hash "mode" "fifo")
    "replies" (hash "RequestPluginPermissions" json-null)))
  (define (requests) (filter (lambda (command) (and (hash? command) (hash-contains? command "RequestPluginPermissions"))) (test-commands)))
  (assert-equal (requests) (list (hash "RequestPluginPermissions" '("ReadApplicationState"))))
  (test-stub "RequestPluginPermissions" (lambda (permissions)
    (set! dispatched (append dispatched (list permissions)))
    (assert-equal (hash-ref (last (requests)) "RequestPluginPermissions") permissions)
    (displayln "mock callback observed")
    (assert-throws (lambda () (yinz-command "GetPluginIds")) "host commands are unavailable")
    json-null))
  (assert-equal dispatched '())
  (test-event (hash "PermissionRequestResult" "Granted"))
  (assert-equal (test-render) "first:granted")
  (assert-equal dispatched '(("ReadApplicationState" "ChangeApplicationState")))
  (assert-equal (length (requests)) 2)
  (test-event (hash "PermissionRequestResult" "Denied"))
  (assert-equal (test-render) "first:granted,last:plugin permissions denied")
  (assert-equal dispatched '(("ReadApplicationState" "ChangeApplicationState") ("ReadApplicationState" "OpenFiles")))
  (test-event (hash "PermissionRequestResult" "Granted"))
  (assert-equal (test-render) "first:granted,last:plugin permissions denied,observer:granted")
  (assert-equal (length (requests)) 3)
  (assert (member "mock callback observed\n" (test-logs)))))
"#,
    );
}

#[test]
fn scheme_installed_callback_dispatch_failures_advance_without_granting_or_stealing_answers() {
    permission_cases(
        r#"
(test "dispatch failures retain FIFO" (lambda ()
  (define initial '())
  (test-load-plugin "./permissions.scm" (hash "configuration" (hash "mode" "errors")
    "replies" (hash "RequestPluginPermissions" (lambda (permissions)
      (set! initial (append initial (list permissions)))
      (when (member "WriteFiles" permissions) (error "immediate failure")) json-null))))
  (assert-equal initial '(("WriteFiles") ("ReadApplicationState")))
  (assert (string-contains? (test-render) "immediate failure"))
  (define later '())
  (test-stub "RequestPluginPermissions" (lambda (permissions)
    (set! later (append later (list permissions)))
    (when (member "RunCommands" permissions) (error "queued failure")) json-null))
  (test-event (hash "PermissionRequestResult" "Granted"))
  (assert (string-contains? (test-render) "first:granted"))
  (assert (string-contains? (test-render) "queued failure"))
  (assert-equal later '(("ReadApplicationState" "RunCommands") ("ReadApplicationState" "ChangeApplicationState")))
  (test-event (hash "PermissionRequestResult" "Granted"))
  (assert-equal (last later) '("ReadApplicationState" "ChangeApplicationState" "OpenFiles"))
  (test-event (hash "PermissionRequestResult" "Granted"))
  (assert (string-contains? (test-render) "last:granted,observer:granted"))
  (assert-equal (length (filter (lambda (c) (and (hash? c) (hash-contains? c "RequestPluginPermissions"))) (test-commands))) 5)))
(test "unsolicited answer cannot settle observer request" (lambda ()
  (test-load-plugin "./permissions.scm" (hash "configuration" (hash "mode" "errors")
    "replies" (hash "RequestPluginPermissions" (lambda (_) (error "offline")))))
  (test-stub "RequestPluginPermissions" json-null)
  (define before (test-render))
  (test-event (hash "PermissionRequestResult" "Granted"))
  (assert-equal (test-render) before)
  (assert-equal (last (test-commands)) (hash "RequestPluginPermissions" '("OpenFiles")))
  (test-event (hash "PermissionRequestResult" "Granted"))
  (assert-equal (test-render) (string-append before ",observer:granted"))))
"#,
    );
}

#[test]
fn scheme_installed_disposal_cancels_only_the_owning_instance_without_the_parent_token() {
    use crate::{plugin_map::RunningPlugin, plugin_process::PluginProcess, test_env::test_env};
    use std::sync::Arc;

    for disposal in ["shared steel", "direct steel"] {
        let mut steel = PluginProcess::new(
            "",
            Path::new("/tmp/disposal.scm"),
            test_env(),
            Arc::default(),
        )
        .unwrap();
        steel.env_mut().generation = Some(steel.generation());
        let mut steel = Some(steel);
        let mut plugin = if disposal == "shared steel" {
            Some(RunningPlugin::new(steel.take().unwrap(), 24, 80))
        } else {
            None
        };
        let env = plugin
            .as_ref()
            .map(RunningPlugin::env)
            .unwrap_or_else(|| steel.as_ref().unwrap().env());
        let parent_cancel = env.cancel.clone();
        let keys = [
            (env.plugin_id, env.client_id, env.generation, "one".into()),
            (env.plugin_id, env.client_id, env.generation, "two".into()),
            (
                env.plugin_id,
                crate::ClientId::new(2),
                env.generation,
                "one".into(),
            ),
            (env.plugin_id, env.client_id, Some(u64::MAX), "one".into()),
            (
                crate::PluginId::new(2),
                env.client_id,
                env.generation,
                "one".into(),
            ),
        ];
        let tokens = keys.each_ref().map(|_| Arc::new(AtomicBool::new(false)));
        RUNS.lock()
            .unwrap()
            .extend(keys.iter().cloned().zip(tokens.iter().cloned()));
        assert!(!parent_cancel.load(Ordering::Acquire));
        if disposal == "direct steel" {
            steel.as_mut().unwrap().dispose_with_cleanup(true);
        } else {
            plugin.as_mut().unwrap().dispose();
        }
        assert!(!parent_cancel.load(Ordering::Acquire));
        for (index, token) in tokens.iter().enumerate() {
            assert_eq!(
                token.load(Ordering::Acquire),
                index < 2,
                "{disposal}: {index}"
            );
        }
        let mut runs = RUNS.lock().unwrap();
        for key in keys {
            assert!(
                runs.remove(&key).is_some(),
                "cleanup still belongs to the worker"
            );
        }
    }
}

#[test]
fn scheme_installed_instance_cancellation_stops_a_running_worker_and_reaps_its_session() {
    use std::sync::{mpsc, Arc};

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("cancel.integration.test.scm");
    std::fs::write(&path, r#"(test "cancel" (lambda () (test-session "start") (displayln "worker is running") (let loop () (loop))))"#).unwrap();
    let mut owned =
        session::OwnedSession::new(crate::testing::fixture_data().path(), None).unwrap();
    let session_root = owned.root().to_owned();
    let pid: i32 = std::fs::read_to_string(session_root.join("server.pid"))
        .unwrap()
        .parse()
        .unwrap();
    let request = Request {
        path,
        root: root.path().to_owned(),
        index: Some(0),
        case: Some(Case {
            name: "cancel".into(),
            options: Default::default(),
        }),
        session: Some(session_root.clone()),
        journal: None,
        manifest: None,
    };
    let mut env = crate::test_env::test_env();
    env.plugin_id = crate::PluginId::new(3);
    let key = (
        env.plugin_id,
        env.client_id,
        env.generation,
        "worker".into(),
    );
    let cancel = Arc::new(AtomicBool::new(false));
    RUNS.lock().unwrap().insert(key.clone(), cancel.clone());
    let (sender, receiver) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let result = invoke(&request, Duration::from_secs(60), &cancel);
        let cleanup = owned.shutdown(&cancel);
        drop(owned);
        sender.send((result, cleanup)).unwrap();
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    // Observe the worker's journal, while also detecting an early worker exit.
    while !std::fs::read_to_string(session_root.join("diagnostics"))
        .unwrap_or_default()
        .contains("worker is running")
    {
        assert!(
            Instant::now() < deadline,
            "worker never reached the running case"
        );
        match receiver.recv_timeout(Duration::from_millis(10)) {
            Err(mpsc::RecvTimeoutError::Timeout) => {},
            result => panic!("worker exited before cancellation: {result:?}"),
        }
    }
    assert!(!env.cancel.load(Ordering::Acquire));
    cancel_instance(&env);
    // This wait includes the server's shutdown, so it must outlast that limit.
    let (result, cleanup) = receiver
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap();
    worker.join().unwrap();
    cleanup.unwrap();
    let report: PluginTestResult = serde_json::from_value(result.unwrap()).unwrap();
    assert_eq!(report.status, "failed");
    assert!(report.error.unwrap().contains("cancelled"));
    assert!(report.output.contains("worker is running"));
    assert_eq!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None),
        Err(nix::errno::Errno::ESRCH),
        "the disposable server must be reaped"
    );
    assert!(!session_root.exists());
    RUNS.lock().unwrap().remove(&key);
}

#[test]
fn scheme_installed_runner_retains_source_errors_filters_and_import_confinement() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("errors.test.scm");
    for (source, expected) in [
        (
            "(test \"missing\" (lambda () (unknown-test-command)))",
            "unknown-test-command",
        ),
        (
            "(test \"mapped\" (lambda ()\n  (void)\n  (error \"mapped failure\")))",
            "errors.test.scm:3:",
        ),
        ("(define no-tests #t)", "no matching tests"),
        (
            "(require \"../outside.scm\") (test \"escape\" (lambda () (void)))",
            "escapes",
        ),
    ] {
        std::fs::write(&path, source).unwrap();
        let report = run(
            crate::testing::fixture_data().path(),
            &path,
            &Default::default(),
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(!report.passed(), "{report:#?}");
        assert!(
            report.tests.iter().any(|test| test
                .error
                .as_deref()
                .is_some_and(|error| error.contains(expected))),
            "expected {expected}: {report:#?}"
        );
    }
    std::fs::write(&path, "(test \"one\" (lambda () (void)))").unwrap();
    let report = run(
        crate::testing::fixture_data().path(),
        &path,
        &PluginTestOptions {
            filter: Some("absent".into()),
            ..Default::default()
        },
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(!report.passed(), "{report:#?}");
    let report = run(
        crate::testing::fixture_data().path(),
        &path,
        &Default::default(),
        None,
        &AtomicBool::new(true),
    )
    .unwrap();
    assert!(report.tests[0]
        .error
        .as_deref()
        .unwrap()
        .contains("cancelled"));
    assert!(yinz_steel::Runtime::new(|_, _, command| Ok(command))
        .unwrap()
        .check("(test \"forbidden production test privilege\" (lambda () #t))")
        .is_err());
}

#[test]
fn scheme_installed_adjacent_tests_preserve_selected_root_and_script_extensions() {
    let root = tempfile::tempdir().unwrap();
    for extension in ["scm", "ss", "sld", "ts", "js", "wasm", "txt"] {
        let entry = root.path().join(format!("plugin.{extension}"));
        let adjacent = [
            format!("plugin.test.{extension}"),
            format!("plugin.integration.test.{extension}"),
        ]
        .map(|name| root.path().join(name));
        std::fs::write(&entry, "").unwrap();
        for path in &adjacent {
            std::fs::write(path, "").unwrap();
        }
        let mut found = vec![];
        discover(&entry, root.path(), PluginTestKind::All, &mut found).unwrap();
        if matches!(extension, "scm" | "ss" | "sld") {
            assert_eq!(found, adjacent);
        } else {
            assert!(found.is_empty(), "{extension}: {found:?}");
        }
        found.clear();
        discover(
            &entry,
            root.path().parent().unwrap(),
            PluginTestKind::All,
            &mut found,
        )
        .unwrap();
        assert!(found.is_empty(), "adjacency stays in selected root");
    }
}

#[test]
fn scheme_mock_records_typed_binary_without_reinterpreting_literal_markers() {
    use serde_json::json;

    let captured = Arc::new(Mutex::new(Capture {
        replies: ["FsWrite", "WebRequest", "SetPaneMetadata"]
            .into_iter()
            .map(|tag| (tag.into(), Value::Null))
            .collect(),
        ..Default::default()
    }));
    let shared = captured.clone();
    let mut runtime = yinz_steel::Runtime::new(move |actor, permission_id, raw| {
        if let Some(write) = raw.get("FsWrite") {
            assert_eq!(
                write,
                &json!({"path":"/tmp/out","contents":{"$yinz-bytes":"AID/"},
                "append":true,"create_dirs":false})
            );
        }
        if let Some(request) = raw.get("WebRequest") {
            assert_eq!(
                request,
                &json!(["https://example.invalid","Post",{"Header":"value"},
                {"$yinz-bytes":"/4AA"},{"trace":"web"},"stream","socks5://proxy.invalid:1080"])
            );
        }
        Capture::command(&shared, actor, permission_id, raw)
    })
    .unwrap();
    runtime.eval(r#"
        (yinz-command (hash "FsWrite" (hash "path" "/tmp/out" "contents" (bytes 0 128 255)
            "append" #t "create_dirs" #f)))
        (yinz-command (hash "WebRequest" (list "https://example.invalid" "Post"
            (hash "Header" "value") (bytes 255 128 0) (hash "trace" "web") "stream" "socks5://proxy.invalid:1080")))
        (yinz-command (hash "Subscribe" (list "WebRequestResult" "Key" "Timer")))
        (yinz-command (hash "SetPaneMetadata" (list (hash "Terminal" 5) "opaque"
            (hash "nested" (list (hash "$yinz-bytes" "AID/"))))))
    "#).unwrap();
    assert_eq!(
        captured.lock().unwrap().commands,
        [
            json!({"FsWrite":{"path":"/tmp/out","contents":[0,128,255],"append":true,"create_dirs":false}}),
            json!({"WebRequest":["https://example.invalid","Post",{"Header":"value"},
            [255,128,0],{"trace":"web"},"stream","socks5://proxy.invalid:1080"]}),
            json!({"Subscribe":["WebRequestResult","Key","Timer"]}),
            json!({"SetPaneMetadata":[{"Terminal":5},"opaque",{"nested":[{"$yinz-bytes":"AID/"}]}]}),
        ]
    );
}

#[test]
fn scheme_mock_retains_root_update_marker_and_expands_nested_marker() {
    use serde_json::json;
    use yinz_types::plugin_data::{DataValue, Mutation, Pred};

    let captured = Arc::new(Mutex::new(Capture {
        replies: [("DataApply".into(), Value::Null)].into(),
        ..Default::default()
    }));
    let shared = captured.clone();
    let mut runtime = yinz_steel::Runtime::new(move |actor, permission_id, raw| {
        let PluginCommand::DataApply { mutations, .. } =
            yinz_steel::binary::decode_command(raw.clone())?
        else {
            panic!("expected DataApply")
        };
        let update = |filter| Mutation::Update {
            entity: "blobs".into(),
            filter,
            values: vec![],
            expect_rev: None,
        };
        assert_eq!(
            mutations,
            [
                update(Pred::Eq("body".into(), DataValue::Blob(vec![0, 128, 255]))),
                update(Pred::Not(Box::new(Pred::Eq(
                    "body".into(),
                    DataValue::Blob(vec![255, 128, 0])
                )))),
            ]
        );
        Capture::command(&shared, actor, permission_id, raw)
    })
    .unwrap();
    runtime.eval(r#"
        (define (pred payload) (hash "Eq" (list "body" (hash "Blob" (hash "$yinz-bytes" payload)))))
        (define (update filter) (hash "Update" (hash "entity" "blobs" "filter" filter "values" '())))
        (yinz-command (hash "DataApply" (hash "namespace" json-null
            "mutations" (list (update (pred "AID/")) (update (hash "Not" (pred "/4AA")))))))
    "#).unwrap();
    assert_eq!(
        captured.lock().unwrap().commands,
        [json!({"DataApply":{"namespace":null,"mutations":[
            {"Update":{"entity":"blobs","filter":{"Eq":["body",{"Blob":{"$yinz-bytes":"AID/"}}]},"values":[]}},
            {"Update":{"entity":"blobs","filter":{"Not":{"Eq":["body",{"Blob":[255,128,0]}]}},"values":[]}}
        ]}})]
    );
}

const WEB_PERMISSIONS: &str = r#"
(yinz-declare-pane)
(define requests '())
(define answers '())
(define observers '())
(define (update event)
  (when (hash-contains? event "PermissionRequestResult")
    (set! observers (append observers (list (length answers))))) #f)
(define (yinz-web-dispatch request)
  (define who (%async-get request "client" json-null))
  (unless (and (equal? %async-actor who) (equal? %async-client who))
    (error "wrong permission scope"))
  (define d (yinz-wait-for-permissions (list (hash-ref request "permission"))))
  (define id (vector-ref d 6))
  (set! requests (append requests (list id)))
  (define (record status)
    (set! answers (append answers (list (list id %async-actor %async-client status)))))
  (yinz-catch (yinz-then d (lambda (_) (record "granted")))
    (lambda (e) (record (trim e))))
  #f)
(define (render rows cols)
  (yinz-json-string (list requests answers (length (hash-keys->list %async-permissions)))))
"#;

type PermissionCalls = Arc<Mutex<Vec<(Option<yinz_plugin_protocol::v1::Actor>, String, Value)>>>;

struct WebPermissions {
    state: State,
    calls: PermissionCalls,
    stubs: Arc<Mutex<Vec<Value>>>,
}

impl WebPermissions {
    fn new() -> Self {
        let calls = PermissionCalls::default();
        let capture = Arc::new(Mutex::new(Capture::default()));
        let shared = Arc::downgrade(&capture);
        let recorded = calls.clone();
        let mut plugin = Runtime::new(move |actor, id, command| {
            if let Some(id) = &id {
                recorded
                    .lock()
                    .unwrap()
                    .push((actor.clone(), id.clone(), command.clone()));
            }
            Capture::command(&shared.upgrade().unwrap(), actor, id, command)
        })
        .unwrap();
        plugin.eval(WEB_PERMISSIONS).unwrap();
        // The owned mock runs directly, without an outer test interpreter
        // driving the callback. Register on the active interpreter and
        // record dispatch independently of Capture's command list.
        let stubs = Arc::new(Mutex::new(Vec::new()));
        let dispatched = stubs.clone();
        plugin.register_json_function("record-dispatch", move |permissions| {
            dispatched.lock().unwrap().push(permissions);
            Ok(Value::Null)
        });
        let callbacks = Arc::downgrade(&capture);
        plugin.register_mock_callbacks(move |name, callback| {
            callbacks
                .upgrade()
                .unwrap()
                .lock()
                .unwrap()
                .callbacks
                .insert(name, callback);
            Ok(())
        });
        plugin
            .eval(
                r#"(%yinz-register-callback "RequestPluginPermissions"
              (%yinz-capture-callback (lambda (permissions) (record-dispatch permissions))))"#,
            )
            .unwrap();
        Self {
            state: tests::web_state(plugin, capture),
            calls,
            stubs,
        }
    }

    fn request(&mut self, mut request: Value, permission: &str) -> String {
        let client = request["client"].as_u64();
        request["permission"] = json!(permission);

        self.state.call("web", request).unwrap();

        tests::assert_default_client(&mut self.state);
        let ids = self.state.plugin().unwrap().value("requests").unwrap();
        let ids = ids.as_array().unwrap();
        let id = ids.last().unwrap().as_str().unwrap();
        assert!(!id.is_empty());
        assert_eq!(ids.iter().filter(|v| *v == id).count(), 1);
        let calls = self.calls.lock().unwrap();
        assert_eq!(calls.len(), ids.len());
        let (actor, actual, command) = calls.last().unwrap();
        assert_eq!(actor.as_ref().map(|a| u64::from(a.id)), client);
        assert_eq!(actual, id);
        assert_eq!(command, &json!({"RequestPluginPermissions":[permission]}));
        id.into()
    }

    fn check(&mut self, expected: Value, pending: usize, answers: &Value) {
        let capture = self.state.capture.lock().unwrap();
        let dispatched: Vec<_> = capture
            .commands
            .iter()
            .filter_map(|c| c.get("RequestPluginPermissions"))
            .collect();
        assert_eq!(json!(dispatched), expected);
        assert_eq!(json!(*self.stubs.lock().unwrap()), expected);
        let active = capture.permissions.requested();
        assert_eq!(
            json!(active),
            if pending == 0 {
                Value::Null
            } else {
                expected.as_array().unwrap().last().unwrap().clone()
            }
        );
        assert!(capture.completions.is_empty());
        drop(capture);
        let plugin = self.state.plugin().unwrap();
        assert_eq!(plugin.value("answers").unwrap(), *answers);
        assert_eq!(
            plugin
                .eval("(length (hash-keys->list %async-permissions))")
                .unwrap()
                .values,
            [pending.to_string()]
        );
    }

    fn detached(&mut self, expected: Value, pending: usize, answers: &mut Value) {
        for request in [json!({}), json!({"client":null})] {
            let id = self.request(request, "RunCommands");
            answers
                .as_array_mut()
                .unwrap()
                .push(json!([id, null, null, "mock permission client"]));
            self.check(expected.clone(), pending, answers);
            self.state
                .plugin()
                .unwrap()
                .invoke("yinz-async-poll", vec![])
                .unwrap();
            self.check(expected.clone(), pending, answers);
        }
    }
}

#[test]
fn detached_web_rejects_private_permission_before_enqueue() {
    tests::installed_web(
        WEB_PERMISSIONS,
        r#"
      (test "detached permission" (lambda ()
        (define calls 0)
        (test-load-plugin "./plugin.scm")
        (test-stub "RequestPluginPermissions" (lambda (_) (set! calls (+ calls 1)) json-null))
        (define ids '())
        (define answers '())
        (define (check request)
          (test-web (hash-insert request "permission" "RunCommands"))
          (define state (yinz-json-parse (test-render)))
          (define id (last (car state)))
          (assert (and (string? id) (> (string-length id) 0) (not (member id ids))))
          (set! ids (append ids (list id)))
          (set! answers (append answers (list (list id json-null json-null "mock permission client"))))
          (assert-equal state (list ids answers 0))
          (test-event (hash "PermissionRequestResult" "Granted"))
          (assert-equal (yinz-json-parse (test-render)) state)
          (assert-equal calls 0)
          (assert-equal (filter (lambda (c) (hash-contains? c "RequestPluginPermissions")) (test-commands)) '()))
        (check (hash "id" 1))
        (check (hash "id" 2 "client" json-null))))
    "#,
    );
    let mut fixture = WebPermissions::new();
    fixture.detached(json!([]), 0, &mut json!([]));
}

#[test]
fn detached_permission_preserves_numeric_fifo() {
    use crate::reply_verifier as rv;
    let mut owner = rv::Owner::new();
    let scope = owner.scope();
    let mut fixture = WebPermissions::new();
    let mut answers = json!([]);
    fixture.detached(json!([]), 0, &mut answers);
    let first = fixture.request(json!({"client":2}), "ReadFiles");
    let one = json!([["ReadFiles"]]);
    fixture.check(one.clone(), 1, &answers);
    let second = fixture.request(json!({"client":3}), "WriteFiles");
    fixture.check(one.clone(), 2, &answers);
    fixture.detached(one, 2, &mut answers);
    let both = json!([["ReadFiles"], ["ReadFiles", "WriteFiles"]]);
    for (id, client, status, answer, pending) in [
        (&first, 2, "Granted", "granted", 1),
        (&second, 3, "Denied", "plugin permissions denied", 0),
    ] {
        fixture
            .state
            .call("event", json!({"PermissionRequestResult":status}))
            .unwrap();
        answers
            .as_array_mut()
            .unwrap()
            .push(json!([id, client, client, answer]));
        fixture.check(both.clone(), pending, &answers);
    }
    fixture
        .state
        .call("event", json!({"PermissionRequestResult":"Granted"}))
        .unwrap();
    fixture.check(both, 0, &answers);
    assert_eq!(
        fixture.state.plugin().unwrap().value("observers").unwrap(),
        json!([4, 5, 6])
    );
    assert!(fixture
        .state
        .capture
        .lock()
        .unwrap()
        .permissions
        .next()
        .is_none());

    drop(scope);
    owner.drain();
    let report = owner.witness.snapshot();
    let enqueues: Vec<_> = report
        .events
        .iter()
        .filter_map(|event| match event {
            rv::Event::Enqueue(key, permissions) => {
                Some((key.actor.get(), key.id.as_str(), permissions.as_str()))
            },
            _ => None,
        })
        .collect();
    assert_eq!(
        enqueues,
        [
            (2, first.as_str(), "[ReadFiles]"),
            (3, second.as_str(), "[WriteFiles]")
        ]
    );
}
