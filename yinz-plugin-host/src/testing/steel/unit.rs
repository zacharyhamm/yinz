use super::*;

#[test]
fn scheme_installed_tests_load_modules_mock_commands_and_advance_deferred_callbacks() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("math.scm"),
        "(provide twice) (define (twice n) (* 2 n))",
    )
    .unwrap();
    std::fs::write(
        root.path().join("plugin.scm"),
        r#"
        (yinz-declare-pane)
        (define text "waiting")
        (define (load config)
          (displayln "plugin loaded")
          (yinz-then (yinz-sleep 0.1) (lambda (ignored) (set! text "awake") #t)))
        (define (render rows cols) (display "printed: ") (displayln text))
        (define (update event)
          (when (equal? event "InputReceived") (yinz-command "GetPluginIds")) #t)
    "#,
    )
    .unwrap();
    let path = root.path().join("plugin.test.scm");
    std::fs::write(&path, r#"
        (require "./math.scm")
        (test "module and assertions" (lambda ()
          (assert-equal (twice 21) 42)
          (assert-throws (lambda () (error "expected failure")) "expected failure")))
        (test "mocked deferred callbacks" (lambda ()
          (assert-equal (yinz-now-ms) 0)
          (assert-equal (yinz-wall-clock-ms) 0)
          (test-load-plugin "./plugin.scm")
          (assert (member "plugin loaded\n" (test-logs)))
          (assert (string-contains? (test-render) "printed: waiting"))
          (test-advance 100)
          (assert-equal (yinz-now-ms) 100)
          (assert-equal (yinz-wall-clock-ms) 100)
          (assert (string-contains? (test-render) "printed: awake"))
          (assert (> (length (test-commands)) 0))
          (test-stub "GetPluginIds" (hash "plugin_id" 7))
          (test-event "InputReceived")
          (test-stub-error "GetPluginIds" "fixture host failure")
          (assert-throws (lambda () (test-event "InputReceived")) "fixture host failure")
          (test-stub "GetPluginIds" (hash "plugin_id" 8))
          (test-event "InputReceived")
          (displayln "captured test output")))
        (test "unstubbed host operation" (lambda ()
          (test-load-plugin "./plugin.scm")
          (assert-throws (lambda () (test-event "InputReceived")) "unstubbed host operation GetPluginIds")))
    "#).unwrap();
    let report = run(
        super::super::fixture_data().path(),
        &path,
        &PluginTestOptions::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
    assert_eq!(report.tests.len(), 3);
    assert!(
        report.tests[1].output.contains("captured test output"),
        "{report:#?}"
    );
}

#[test]
fn scheme_test_wall_clock_steps_leave_monotonic_time_and_events_unchanged() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("plugin.scm"),
        r#"
        (yinz-declare-pane)
        (define events 0)
        (define (update event) (set! events (+ events 1)) #t)
        (define (render rows cols)
          (string-append (number->string (yinz-now-ms)) "/"
            (number->string (yinz-wall-clock-ms)) "/" (number->string events)))
    "#,
    )
    .unwrap();
    let path = root.path().join("plugin.test.scm");
    std::fs::write(
        &path,
        r#"
        (test "independent clocks" (lambda ()
          (test-load-plugin "./plugin.scm")
          (test-step-wall-clock -474)
          (assert-equal (yinz-now-ms) 0)
          (assert-equal (yinz-wall-clock-ms) -474)
          (assert (string-contains? (test-render) "0/-474/0"))
          (test-advance 60000)
          (assert-equal (yinz-now-ms) 60000)
          (assert-equal (yinz-wall-clock-ms) 59526)
          (assert (string-contains? (test-render) "60000/59526/1"))
          (test-step-wall-clock 474)
          (assert (string-contains? (test-render) "60000/60000/1"))
          (assert-throws (lambda () (test-step-wall-clock 0.5)) "signed integer")
          (assert-throws (lambda () (test-step-wall-clock 9223372036854775807)) "overflow")
          (assert-throws (lambda () (test-advance 9223372036854775807)) "overflow")
          (assert-equal (yinz-now-ms) 60000)
          (assert-equal (yinz-wall-clock-ms) 60000)
          (assert (string-contains? (test-render) "60000/60000/1"))))
    "#,
    )
    .unwrap();
    let report = run(
        super::super::fixture_data().path(),
        &path,
        &PluginTestOptions::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
}

#[test]
fn scheme_installed_tests_check_the_pane_declaration_as_the_host_does() {
    let root = tempfile::tempdir().unwrap();
    for (name, source) in [
        (
            "headless.scm",
            r#"(define (load config) #t) (define (update event) (yinz-command "HideSelf") #t)"#,
        ),
        (
            "pane.scm",
            r#"(yinz-declare-pane-unless "duplicate" "true")
               (define (load config)
                 (unless (and (hash-contains? config "duplicate")
                              (equal? (hash-ref config "duplicate") "true"))
                   (yinz-command "HideSelf")))
               (define (update event) (yinz-command "HideSelf") #t)"#,
        ),
        (
            "hidden.scm",
            "(begin (yinz-declare-pane)) (define (load config) #t)",
        ),
    ] {
        std::fs::write(root.path().join(name), source).unwrap();
    }
    let path = root.path().join("plugin.test.scm");
    std::fs::write(
        &path,
        r#"
        (test "a headless plugin cannot use its own pane" (lambda ()
          (test-load-plugin "./headless.scm")
          (assert-equal (test-pane-declared?) #f)
          (assert-throws (lambda () (test-event "InputReceived"))
            "'HideSelf' needs the plugin's own pane")))
        (test "a declared pane follows the configuration" (lambda ()
          (test-load-plugin "./pane.scm" (hash "replies" (hash "HideSelf" json-null)))
          (assert-equal (test-pane-declared?) #t)
          (test-event "InputReceived")))
        (test "the declaration is undone by its configuration" (lambda ()
          (test-load-plugin "./pane.scm" (hash "configuration" (hash "duplicate" "true")))
          (assert-equal (test-pane-declared?) #f)))
        (test "a configuration value is read as the host spells it" (lambda ()
          (test-load-plugin "./pane.scm" (hash "configuration" (hash "duplicate" #t)))
          (assert-equal (test-pane-declared?) #f)))
        (test "a declaration the scan cannot see fails the load" (lambda ()
          (assert-throws (lambda () (test-load-plugin "./hidden.scm"))
            "(yinz-declare-pane) must appear literally at the top level of the entry file")))
    "#,
    )
    .unwrap();
    let report = run(
        super::super::fixture_data().path(),
        &path,
        &PluginTestOptions::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
    assert_eq!(report.tests.len(), 5);
}

#[test]
fn scheme_installed_integration_tests_use_the_disposable_session() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("plugin.scm"),
        r#"(yinz-declare-pane) (define (render rows columns) "scheme integration ready")"#,
    )
    .unwrap();
    let path = root.path().join("plugin.integration.test.scm");
    std::fs::write(
        &path,
        r#"
        (test "real session" (lambda ()
          (test-session "start")
          (test-session "load" (hash "path" "./plugin.scm"))
          (test-wait-for-text "scheme integration ready")))
    "#,
    )
    .unwrap();
    let report = run(
        super::super::fixture_data().path(),
        &path,
        &PluginTestOptions::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
    assert_eq!(report.tests[0].kind, PluginTestKind::Integration);
}

#[test]
fn scheme_installed_locations_work_before_load_and_copy_dependencies() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("lib")).unwrap();
    std::fs::write(
        root.path().join("lib/text.scm"),
        "(provide label) (define label \"copied graph ready\")",
    )
    .unwrap();
    std::fs::write(
        root.path().join("reader 日本.scm"),
        r#"
        (require "./lib/text.scm")
        (yinz-declare-pane)
        (define own-location (yinz-plugin-location))
        (define helper (yinz-plugin-resolve "./lib/text.scm"))
        (define (render rows cols)
          (if (and (string-contains? own-location "reader") (string-contains? helper "text.scm"))
              label "identity unavailable"))
    "#,
    )
    .unwrap();
    let unit = root.path().join("locations.test.scm");
    std::fs::write(
        &unit,
        r#"
        (define location-before-case (test-location))
        (define target-before-case (test-resolve "./reader 日本.scm"))
        (test "mock identity" (lambda ()
          (assert (string-contains? location-before-case "locations.test.scm"))
          (assert-equal target-before-case (test-resolve target-before-case))
          (assert-throws (lambda () (test-resolve "../escape.scm")))
          (test-load-plugin target-before-case)
          (assert-equal (test-render) "copied graph ready")))
    "#,
    )
    .unwrap();
    let report = run(
        super::super::fixture_data().path(),
        &unit,
        &Default::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
    let integration = root.path().join("locations.integration.test.scm");
    std::fs::write(
        &integration,
        r#"
        (test "copy graph" (lambda ()
          (define copy (test-copy-plugin "./reader 日本.scm" "日本 copy"))
          (assert (string-contains? copy "reader"))
          (assert-throws (lambda () (test-copy-plugin "./reader 日本.scm" "日本 copy")))
          (assert-throws (lambda () (test-copy-plugin "./reader 日本.scm" "../escape")))
          (test-session "start")
          (test-session "load" (hash "path" copy))
          (test-wait-for-text "copied graph ready")))
    "#,
    )
    .unwrap();
    let report = run(
        super::super::fixture_data().path(),
        &integration,
        &Default::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
}

#[test]
fn scheme_installed_locations_keep_parent_imports_through_reload_workers_and_aliases() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("src")).unwrap();
    std::fs::write(
        root.path().join("shared.scm"),
        "(provide label) (define label \"parent import ready\")",
    )
    .unwrap();
    std::fs::write(
        root.path().join("src/main.scm"),
        r#"
        (require "../shared.scm")
        (yinz-declare-pane)
        (define own-location (yinz-plugin-location))
        (define sibling-location (yinz-plugin-resolve "../shared.scm"))
        (define phase "unloaded")
        (define ready #f)
        (yinz-register-workers (hash "identity" (lambda (name payload)
          (yinz-post-plugin "identity" (yinz-json-string
            (list label (yinz-plugin-location) (yinz-plugin-resolve "../shared.scm")))))))
        (define (load config)
          (unless (equal? own-location (hash-ref config "expected"))
            (error "copy identity changed"))
          (set! phase (hash-ref config "phase"))
          (yinz-command (hash "Subscribe" '("CustomMessage" "Key")))
          (yinz-post-worker "identity" "probe" ""))
        (define (update event)
          (when (and (hash? event) (hash-contains? event "Key"))
            (set! phase "await reload"))
          (when (and (hash? event) (hash-contains? event "CustomMessage"))
            (define reply (yinz-json-parse (cadr (hash-ref event "CustomMessage"))))
            (unless (equal? reply (list label own-location sibling-location))
              (error "worker lost copy identity"))
            (set! ready #t))
          #t)
        (define (render rows cols)
          (if ready (string-append phase " " label) "waiting for worker identity"))
    "#,
    )
    .unwrap();
    let binary = super::super::binary()
        .unwrap()
        .to_string_lossy()
        .replace('\'', "'\\''");
    let command = format!(
        "'{binary}' --session plugin-test action reconfigure --file \"$HOME/aliases.kdl\" && exec '{binary}' --session plugin-test action launch-or-focus-plugin copied-reader"
    );
    let path = root.path().join("copy.integration.test.scm");
    let script = r#"
        (test "nested copy" (hash "grants" '("RunCommands")) (lambda ()
          (define copy (test-copy-plugin "./src/main.scm" "日本 copy #?%23"))
          (assert (string-contains? copy "git://plugin?"))
          (test-session "fixture" (hash
            "files" (hash "aliases.kdl" (string-append
              "plugins { copied-reader location=" (yinz-json-string copy)
              " { expected " (yinz-json-string copy) "; phase \"alias\"; }; }"))
            "commands" (hash "launch-copy-alias" COMMAND)))
          (test-session "start")
          (test-session "load" (hash "path" copy
            "configuration" (hash "expected" copy "phase" "loaded")))
          (test-wait-for-text "loaded parent import ready")
          (test-session "key" "r")
          (test-wait-for-text "await reload parent import ready")
          (test-session "reload" (hash "path" copy))
          (test-wait-for-text "loaded parent import ready")
          (test-session "stop" (hash "path" copy))
          (test-wait-for "terminal restored" (lambda ()
            (define screen (test-session "screen"))
            (and (string-contains? screen "yinz-test>")
                 (not (string-contains? screen "parent import ready")))))
          (test-session "text" "launch-copy-alias")
          (test-session "key" "Enter")
          (test-wait-for-text "alias parent import ready")))
    "#
    .replace("COMMAND", &serde_json::to_string(&command).unwrap());
    std::fs::write(&path, script).unwrap();
    let report = run(
        super::super::fixture_data().path(),
        &path,
        &Default::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
}

#[test]
fn scheme_installed_rpc_uses_authenticated_plugins_and_releases_errors_and_timeouts() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("rpc-target.scm"),
        r#"
      (yinz-declare-pane)
      (define ready #f)
      (define calls 0)
      (define (load configuration)
        (yinz-then (yinz-wait-for-permissions '("ReadCliPipes" "MessageAndLaunchOtherPlugins"))
          (lambda (_)
            (yinz-rpc-handle "echo" (lambda (payload call)
              (set! calls (+ calls 1))
              (yinz-request-render)
              (hash "payload" payload "source" (hash-ref call "source"))))
            (yinz-rpc-handle "fail" (lambda (payload call) (error "expected remote failure")))
            (yinz-rpc-handle "wait" (lambda (payload call) (yinz-deferred)))
            (yinz-rpc-handle "large" (lambda (payload call) (make-string 33000 #\x)))
            (set! ready #t) (yinz-request-render))))
      (define (render rows columns)
        (if ready (string-append "rpc ready, calls:" (number->string calls)) "waiting for grants"))
    "#,
    )
    .unwrap();
    let path = root.path().join("rpc.integration.test.scm");
    std::fs::write(&path, r#"
      (test "authenticated RPC" (hash "grants" '("ReadCliPipes" "MessageAndLaunchOtherPlugins"))
        (lambda ()
          (test-session "start")
          (test-session "load" (hash "path" "./rpc-target.scm"))
          (test-wait-for-text "rpc ready, calls:0")
          (define (call name payload timeout)
            (test-session "rpc" (hash "plugin" "./rpc-target.scm" "name" name
              "payload" payload "timeoutMs" timeout)))
          (define payload (hash "unicode" "日本語" "integer" 18446744073709551615))
          (define reply (call "echo" payload 3000))
          (assert-equal (hash-ref reply "payload") payload)
          (assert (integer? (hash-ref (hash-ref reply "source") "Plugin")))
          (test-wait-for-text "rpc ready, calls:1")
          (test-session "pipe" (hash "plugin" "./rpc-target.scm" "name" "yinz_rpc_call"
            "payload" (yinz-json-string (hash "version" 1 "call_id" "forged" "name" "echo" "payload" "forged"))))
          (assert-throws (lambda () (call "fail" json-null 3000)) "expected remote failure")
          (assert-throws (lambda () (call "wait" json-null 25)) "RPC timed out")
          (assert-throws (lambda () (call "large" json-null 3000)) "exceeds 32 KiB")
          (call "echo" "still live" 3000)
          (test-wait-for-text "rpc ready, calls:2")))
    "#).unwrap();
    let report = run(
        super::super::fixture_data().path(),
        &path,
        &PluginTestOptions::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
}

#[test]
fn scheme_installed_tests_bound_execution_and_retain_pre_timeout_logs() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("loop.test.scm");
    std::fs::write(
        &path,
        r#"(test "loop" (lambda () (displayln "before deadline") (let loop () (loop))))"#,
    )
    .unwrap();
    let report = run(
        super::super::fixture_data().path(),
        &path,
        &PluginTestOptions {
            timeout_ms: 10000,
            ..Default::default()
        },
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(!report.passed(), "{report:#?}");
    assert!(
        report.tests[0]
            .error
            .as_deref()
            .unwrap()
            .contains("deadline"),
        "{report:#?}"
    );
    assert!(
        report.tests[0].output.contains("before deadline"),
        "{report:#?}"
    );
}

#[test]
fn scheme_test_targets_are_confined_and_preserve_escaped_names() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let entry = root.path().join("case.test.scm");
    std::fs::write(&entry, "").unwrap();
    let file = root.path().join("reader #?%23.scm");
    std::fs::write(&file, "").unwrap();
    let external = outside.path().join("external.scm");
    std::fs::write(&external, "").unwrap();
    std::os::unix::fs::symlink(&external, root.path().join("escape.scm")).unwrap();
    let sources = Sources {
        entry,
        root: root.path().canonicalize().unwrap(),
    };
    let expected = url::Url::from_file_path(file.canonicalize().unwrap())
        .unwrap()
        .to_string();
    assert_eq!(
        sources
            .resolve_test_path("./reader%20%23%3F%2523.scm")
            .unwrap(),
        expected
    );
    assert_eq!(sources.resolve_test_path(&expected).unwrap(), expected);
    for path in [
        "./escape.scm",
        "../external.scm",
        "./case.test.scm?query",
        "https://example.com/plugin.scm",
        "yinz:plugin",
        "./case.ts",
    ] {
        assert!(sources.resolve_test_path(path).is_err(), "{path}");
    }
    let path = root.path().join("grants.test.scm");
    std::fs::write(&path, "(test \"grants\" (hash \"grants\" '(\"RunCommands\")) (lambda () (error \"must not run\")))").unwrap();
    let report = run(
        super::super::fixture_data().path(),
        &path,
        &PluginTestOptions::default(),
        Some(&[]),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(!report.passed(), "{report:#?}");
    assert!(
        report.tests[0]
            .error
            .as_deref()
            .unwrap()
            .contains("exceed the calling plugin"),
        "{report:#?}"
    );
}

#[test]
fn scheme_test_targets_allow_root_aliases_but_reject_internal_symlinks() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().canonicalize().unwrap();
    let root = directory.join("root");
    std::fs::create_dir(&root).unwrap();
    let file = root.join("reader #?%23.scm");
    let external = directory.join("external.scm");
    for path in [root.join("case.test.scm"), file.clone(), external.clone()] {
        std::fs::write(path, "").unwrap();
    }
    let alias = directory.join("alias");
    let root_alias = directory.join("root-alias");
    for (target, link) in [
        (&directory, alias.clone()),
        (&root, root_alias.clone()),
        (&file, root.join("link.scm")),
        (&root, root.join("loop")),
        (&external, root.join("escape.scm")),
        (&directory, root.join("outside")),
    ] {
        std::os::unix::fs::symlink(target, link).unwrap();
    }
    let expected = url::Url::from_file_path(&file).unwrap().to_string();
    for aliased_root in [alias.join("root"), root_alias] {
        for source_root in [&root, &aliased_root] {
            let sources = Sources {
                entry: aliased_root.join("case.test.scm"),
                root: source_root.clone(),
            };
            let base = url::Url::from_file_path(&sources.entry).unwrap();
            let aliased_url = base.join("./reader%20%23%3F%2523.scm").unwrap();
            for path in [
                "./reader%20%23%3F%2523.scm",
                aliased_url.as_str(),
                &expected,
            ] {
                assert_eq!(sources.resolve_test_path(path).unwrap(), expected, "{path}");
            }
            for path in [
                "./link.scm",
                "./loop/reader%20%23%3F%2523.scm",
                "./escape.scm",
                "./outside/external.scm",
                "../external.scm",
            ] {
                assert!(sources.resolve_test_path(path).is_err(), "{path}");
                let absolute = base.join(path).unwrap();
                assert!(
                    sources.resolve_test_path(absolute.as_str()).is_err(),
                    "{absolute}"
                );
            }
        }
    }
}

#[test]
fn test_resolution_does_not_anchor_to_a_colliding_fixture_filename() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().canonicalize().unwrap();
    std::fs::create_dir(directory.join("nested")).unwrap();
    for name in [
        "case.test.scm",
        "actual.scm",
        "nested/anchor.scm",
        "nested/link.scm",
    ] {
        std::fs::write(directory.join(name), "").unwrap();
    }
    std::os::unix::fs::symlink(
        directory.join("nested/anchor.scm"),
        directory.join("__test_resolution__.scm"),
    )
    .unwrap();
    std::os::unix::fs::symlink(directory.join("actual.scm"), directory.join("link.scm")).unwrap();
    let sources = Sources {
        entry: directory.join("case.test.scm"),
        root: directory.clone(),
    };
    assert_eq!(
        sources.resolve_test_path("./actual.scm").unwrap(),
        url::Url::from_file_path(directory.join("actual.scm"))
            .unwrap()
            .as_str()
    );
    assert!(sources.resolve_test_path("./link.scm").is_err());
}

macro_rules! builtin_scheme_suites {
    ($kind:ident; $($name:ident => $tag:literal),* $(,)?) => { $(
        #[test]
        fn $name() {
            let data = tempfile::tempdir().unwrap();
            yinz_steel_builtins::install(&yinz_steel_builtins::asset_dir(), data.path()).unwrap();
            let report = super::super::run_named(
                data.path(), Path::new(""), $tag,
                &PluginTestOptions { kind: PluginTestKind::$kind, timeout_ms: 30000, ..Default::default() },
                None, &AtomicBool::new(false),
            ).unwrap();
            assert!(report.passed(), "{report:#?}");
            assert!(!report.tests.is_empty());
        }
    )* };
}
builtin_scheme_suites! {
    Unit;
    scheme_builtin_agent_opencode_unit => "agent-opencode",
    scheme_builtin_tab_bar_unit => "tab-bar",
    scheme_builtin_compact_bar_unit => "compact-bar",
    scheme_builtin_status_bar_unit => "status-bar",
}
builtin_scheme_suites! {
    Integration;
    scheme_builtin_agent_policy_integration => "agent-policy",
    scheme_builtin_context_menu_integration => "context-menu",
    scheme_builtin_tab_bar_integration => "tab-bar",
    scheme_builtin_compact_bar_integration => "compact-bar",
    scheme_builtin_status_bar_integration => "status-bar",
    scheme_builtin_session_palette_integration => "session-palette",
    scheme_builtin_layout_palette_integration => "layout-palette",
    scheme_builtin_plugin_palette_integration => "plugin-palette",
    scheme_builtin_configuration_palette_integration => "configuration-palette",
    scheme_builtin_agent_exit_integration => "agent-exit",
}

/// `web` ships no driver, which is not a fault in the installation. A missing driver of any other
/// SDK builtin is.
#[test]
fn builtin_without_installed_tests_is_not_a_broken_installation() {
    let data = tempfile::tempdir().unwrap();
    yinz_steel_builtins::install(&yinz_steel_builtins::asset_dir(), data.path()).unwrap();
    let run = |name: &str, kind| {
        let error = super::super::run_named(
            data.path(),
            Path::new(""),
            name,
            &PluginTestOptions {
                kind,
                timeout_ms: 30000,
                ..Default::default()
            },
            None,
            &AtomicBool::new(false),
        )
        .unwrap_err();
        format!("{error:#}")
    };
    for kind in [
        PluginTestKind::All,
        PluginTestKind::Integration,
        PluginTestKind::Unit,
    ] {
        let error = run("web", kind);
        assert!(
            error.starts_with("yinz:web has no installed tests")
                && error.contains("docs/PLUGIN_TESTING.md"),
            "{error}"
        );
    }
    let driver = data
        .path()
        .join("plugins/builtins/file-finder.integration.test.scm");
    std::fs::remove_file(&driver).unwrap();
    for kind in [PluginTestKind::All, PluginTestKind::Integration] {
        let error = run("file-finder", kind);
        assert!(
            error.contains("file-finder.integration.test.scm"),
            "{error}"
        );
        assert!(!error.contains("no installed tests"), "{error}");
    }
}

/// `yinz-web-agent-app` is public SDK for custom web plugins. The builtin app does not load it.
#[test]
fn scheme_web_agent_app_unit() {
    let data = tempfile::tempdir().unwrap();
    yinz_steel_builtins::install(&yinz_steel_builtins::asset_dir(), data.path()).unwrap();
    let report = super::super::run(
        data.path(),
        &data.path().join("plugins/builtins/web-app.test.scm"),
        &PluginTestOptions {
            kind: PluginTestKind::Unit,
            timeout_ms: 30000,
            ..Default::default()
        },
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
    assert_eq!(report.tests.len(), 24, "{report:#?}");
}

#[test]
fn scheme_builtin_agent_opencode_integration() {
    let data = super::super::fixture_data();
    let entry = yinz_steel_builtins::builtin_path(data.path(), "agent-opencode").unwrap();
    let suite = entry.with_extension("integration.test.scm");
    // Same-generation registration of the embedded descriptor would still pass the stop assertion.
    for (path, stock, customized) in [
        (
            entry,
            "\"model_args\" '(\"--model\"",
            "\"model_args\" '(\"--fixture-model\"",
        ),
        (
            suite,
            "agent-args:<--model><fixture/model>",
            "agent-args:<--fixture-model><fixture/model>",
        ),
    ] {
        let source = std::fs::read_to_string(&path).unwrap();
        assert_eq!(source.matches(stock).count(), 1, "{}", path.display());
        std::fs::write(path, source.replacen(stock, customized, 1)).unwrap();
    }
    let report = super::super::run_named(
        data.path(),
        Path::new(""),
        "agent-opencode",
        &PluginTestOptions {
            kind: PluginTestKind::Integration,
            timeout_ms: 30000,
            ..Default::default()
        },
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
    assert!(!report.tests.is_empty());
}

#[test]
fn client_timezone_installed_mock_helpers_require_explicit_stubs() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("plugin.scm"),
        r#"
(yinz-declare-pane)
(define state json-null)
(define (load config) (set! state (yinz-client-timezone)))
(define (update event)
  (set! state (list (yinz-client-timezone 9) (yinz-client-utc-offset 0 9) event)) #t)
(define (render rows cols) (yinz-json-string state))
"#,
    )
    .unwrap();
    let path = root.path().join("plugin.test.scm");
    std::fs::write(&path, r#"
(test "unstubbed timezone" (lambda ()
  (assert-throws (lambda () (test-load-plugin "./plugin.scm")) "unstubbed host operation GetClientTimezone")))
(test "nullable timezone helpers and event" (lambda ()
  (test-load-plugin "./plugin.scm" (hash "replies" (hash "GetClientTimezone" "America/Chicago")))
  (assert (string-contains? (test-render) "America/Chicago"))
  (test-stub "GetClientTimezone" json-null)
  (test-stub "GetLocalUtcOffset" json-null)
  (test-event (hash "ClientTimezoneChanged" (hash "client_id" 9 "timezone" json-null)))
  (assert (string-contains? (test-render) "[null,null,"))))
"#).unwrap();
    let report = run(
        super::super::fixture_data().path(),
        &path,
        &PluginTestOptions::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
}

#[test]
fn web_transport_installed_harness_calls_handler() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("plugin.scm"),
        r#"
        (define (yinz-web-dispatch request)
          (yinz-command (hash "HttpRespond" (hash "request_id" (hash-ref request "id")
            "response" "{\"status\":204,\"headers\":{},\"body\":\"\"}"))) #f)
    "#,
    )
    .unwrap();
    let path = root.path().join("plugin.test.scm");
    std::fs::write(
        &path,
        r#"
        (test "web transport" (lambda ()
          (test-load-plugin "./plugin.scm" (hash "grants" '("RunCommands")))
          (test-stub "HttpRespond" json-null)
          (test-web (hash "id" 17 "client" 1))
          (assert (hash-contains? (last (test-commands)) "HttpRespond"))))
    "#,
    )
    .unwrap();
    let report = run(
        super::super::fixture_data().path(),
        &path,
        &PluginTestOptions::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
}

#[test]
fn web_sdk_installed_harness_publication_routes_and_agent_view() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("plugin.scm"),r#"
      (define (load config)
        (yinz-web-assets "/static/" "static")
        (yinz-web-page "/" "text/html; charset=utf-8" (lambda () (yinz-h "p" (hash) "<safe>"))))
      (yinz-web-route "GET" "/api/test" (lambda (_) (yinz-then (yinz-agent-view (hash "op" "list")) (lambda (v) (yinz-web-json v)))))
    "#).unwrap();
    let path = root.path().join("plugin.test.scm");
    std::fs::write(&path,r#"
      (test "SDK publication and deferred route" (lambda ()
        (test-load-plugin "./plugin.scm" (hash "grants" '("RunCommands") "replies" (hash "HttpAssets" json-null "HttpPublish" json-null)))
        (test-stub "HttpRespond" json-null)
        (test-stub "Subscribe" json-null)
        (test-stub "SetTimeout" json-null)
        (test-stub "AgentView" json-null)
        (test-web (hash "id" 1 "client" 1 "method" "GET" "path" "/api/test" "segments" '("api" "test") "deadline_ms" 9000000000000))
        (define call (hash-ref (last (test-commands)) "AgentView"))
        (test-event (hash "CustomMessage" (list "agent-view-response" (yinz-json-string (hash "id" (hash-ref call "id") "reply" (hash "ok" #f))))))
        (assert (hash-contains? (last (test-commands)) "HttpRespond"))))
    "#).unwrap();
    let report = run(
        super::super::fixture_data().path(),
        &path,
        &PluginTestOptions::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
}

pub(super) fn installed_web(plugin: &str, case: &str) {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("plugin.scm"), plugin).unwrap();
    let entry = root.path().join("plugin.test.scm");
    std::fs::write(&entry, case).unwrap();
    let report = run(
        super::super::fixture_data().path(),
        &entry,
        &Default::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
}

#[test]
fn detached_web_preserves_scoped_command_budget() {
    installed_web(
        r#"
      (define (nest n action)
        (if (= n 0) action (nest (- n 1) (hash "SkipConfirm" (hash "action" action)))))
      (define (yinz-web-dispatch request)
        (define client (%async-get request "client" json-null))
        (unless (and (equal? %async-actor client) (equal? %async-client client))
          (error "wrong web scope"))
        (define action (nest (hash-ref request "depth") (hash "SearchInput" (hash "input" (bytes 0 128 255)))))
        (yinz-command (hash "SetContextMenu" (hash "request_id" 13 "items"
          (list (hash "actions" (list action))))))
        #f)
    "#,
        r#"
      (test "web scope" (lambda ()
        (define calls 0)
        (define (nest n action)
          (if (= n 0) action (nest (- n 1) (hash "SkipConfirm" (hash "action" action)))))
        (define expected (hash "request_id" 13 "items" (list (hash "actions"
          (list (nest 27 (hash "SearchInput" (hash "input" '(0 128 255)))))))))
        (test-load-plugin "./plugin.scm")
        (test-stub "SetContextMenu" (lambda (menu)
          (assert-equal menu expected) (set! calls (+ calls 1)) json-null))
        (define (check request)
          (define before calls)
          (define (send n) (test-web (hash-insert request "depth" n)))
          (define (verify n)
            (assert-equal calls (+ before n))
            (assert-equal (length (test-commands)) calls)
            (assert-equal (last (test-commands)) (hash "SetContextMenu" expected)))
          (send 27) (verify 1)
          (assert-throws (lambda () (send 28)) "JSON bridge nesting exceeds 64")
          (verify 1)
          (send 27) (verify 2))
        (check (hash "id" 1))
        (check (hash "id" 2 "client" json-null))
        (check (hash "id" 3 "client" 7))))
    "#,
    );
}

pub(super) fn web_state(plugin: Runtime, capture: Arc<Mutex<Capture>>) -> State {
    State {
        sources: Sources {
            entry: "plugin.scm".into(),
            root: ".".into(),
        },
        capture,
        plugin: Some(plugin),
        session: None,
        started: Instant::now(),
        pending: String::new(),
        now: Arc::default(),
        wall_clock: Arc::default(),
    }
}

pub(super) fn assert_default_client(state: &mut State) {
    for name in ["%async-actor", "%async-client"] {
        assert_eq!(state.plugin().unwrap().value(name).unwrap(), 1);
    }
}

#[test]
fn web_restores_default_client_after_success_and_error() {
    let mut plugin = Runtime::new(|_, _, _| panic!("unexpected callback")).unwrap();
    plugin
        .eval(
            r#"
        (define observed #f)
        (define (yinz-web-dispatch request)
          (set! observed (list %async-actor %async-client))
          (when (hash-ref request "fail") (error "handler failed"))
          #f)
    "#,
        )
        .unwrap();
    let mut state = web_state(plugin, Arc::default());
    for mut request in [json!({}), json!({"client":null}), json!({"client":7})] {
        for fail in [false, true] {
            request["fail"] = json!(fail);
            let result = state.call("web", request.clone());
            assert_default_client(&mut state);
            if fail {
                let error = result.unwrap_err();
                assert!(format!("{error:#}").contains("handler failed"), "{error:#}");
            } else {
                result.unwrap();
            }
            assert_eq!(
                state.plugin().unwrap().value("observed").unwrap(),
                json!([request["client"], request["client"]])
            );
        }
    }
}
