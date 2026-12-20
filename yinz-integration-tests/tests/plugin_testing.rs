use std::{collections::BTreeSet, path::Path, sync::atomic::AtomicBool};
use yinz_types::authoring::{PluginTestKind, PluginTestOptions};

fn installed_builtins() -> tempfile::TempDir {
    let data = tempfile::tempdir().unwrap();
    yinz_steel_builtins::install(&yinz_steel_builtins::asset_dir(), data.path()).unwrap();
    data
}

#[path = "unit/builtin_sessions/mod.rs"]
mod native;
fn stale_install(tag: &str) -> tempfile::TempDir {
    let data = installed_builtins();
    let dir = data.path().join("plugins/builtins");
    let files = [
        dir.join(format!("{tag}.scm")),
        dir.join(format!("{tag}.integration.test.scm")),
        dir.join("unrelated"),
    ];
    for file in &files {
        assert!(!file.try_exists().unwrap());
        std::fs::write(file, "(invalid").unwrap();
    }
    yinz_steel_builtins::install(&yinz_steel_builtins::asset_dir(), data.path()).unwrap();
    for file in files {
        assert_eq!(std::fs::read_to_string(file).unwrap(), "(invalid");
    }
    data
}

macro_rules! builtin_cases {
    ($($run:ident => $tag:literal, $clean:ident $(, $stale:ident)?;)+) => {
        const CASE_TAGS: &[&str] = &[$($tag),+];
        $(
            #[test]
            fn $clean() {
                native::$run(installed_builtins().path());
            }
            $(
                #[test]
                fn $stale() {
                    native::$run(stale_install($tag).path());
                }
            )?
        )+
    };
}

builtin_cases! {
    compact_bar => "compact-bar", installed_builtin_compact_bar, installed_builtin_compact_bar_stale;
    tab_bar => "tab-bar", installed_builtin_tab_bar, installed_builtin_tab_bar_stale;
    status_bar => "status-bar", installed_builtin_status_bar, installed_builtin_status_bar_stale;
    context_menu => "context-menu", installed_builtin_context_menu;
    link => "link", installed_builtin_link, installed_builtin_link_stale;
    multiple_select => "multiple-select", installed_builtin_multiple_select, installed_builtin_multiple_select_stale;
    file_finder => "file-finder", installed_builtin_file_finder, installed_builtin_file_finder_stale;
    new_agent => "new-agent", installed_builtin_new_agent, installed_builtin_new_agent_stale;
    project_store => "project-store", installed_builtin_project_store, installed_builtin_project_store_stale;
    agent_policy => "agent-policy", installed_builtin_agent_policy, installed_builtin_agent_policy_stale;
    agent_exit => "agent-exit", installed_builtin_agent_exit, installed_builtin_agent_exit_stale;
    quit_confirmation => "quit-confirmation", installed_builtin_quit_confirmation, installed_builtin_quit_confirmation_stale;
    session_palette => "session-palette", installed_builtin_session_palette, installed_builtin_session_palette_stale;
    layout_palette => "layout-palette", installed_builtin_layout_palette, installed_builtin_layout_palette_stale;
    plugin_palette => "plugin-palette", installed_builtin_plugin_palette, installed_builtin_plugin_palette_stale;
    configuration_palette => "configuration-palette", installed_builtin_configuration_palette, installed_builtin_configuration_palette_stale;
    configuration => "configuration", installed_builtin_configuration, installed_builtin_configuration_stale;
    shared_test => "shared-test", installed_builtin_shared_test;
    strider => "strider", installed_builtin_strider, installed_builtin_strider_stale;
}

fn validate_inventory(data: &Path, cases: &[&str]) -> Result<(), String> {
    let required: BTreeSet<_> = yinz_runtime::builtins::BUILTIN_PLUGIN_NAMES
        .iter()
        .copied()
        .filter(|name| !matches!(*name, "web" | "agent-service"))
        .collect();
    let registered: BTreeSet<_> = cases.iter().copied().collect();
    if registered.len() != cases.len() || registered != required {
        return Err(format!("expected {required:?}, got {cases:?}"));
    }
    fn check(dir: &Path) -> Result<(), String> {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                check(&path)?
            } else if path.extension().is_some_and(|ext| ext == "scm") {
                return Err(format!("unexpected source {path:?}"));
            }
        }
        Ok(())
    }
    check(&data.join("plugins/builtins"))
}

#[test]
fn builtin_inventory_matches_registry() {
    validate_inventory(installed_builtins().path(), CASE_TAGS).unwrap();
}

#[test]
fn builtin_inventory_rejects_invalid_cases_and_sources() {
    let data = installed_builtins();
    assert!(validate_inventory(data.path(), &CASE_TAGS[1..]).is_err());
    for extra in [CASE_TAGS[0], "unknown"] {
        let mut cases = CASE_TAGS.to_vec();
        cases.push(extra);
        assert!(validate_inventory(data.path(), &cases).is_err());
    }
    std::fs::write(
        data.path()
            .join("plugins/builtins/web/stale.integration.test.scm"),
        "",
    )
    .unwrap();
    assert!(validate_inventory(data.path(), CASE_TAGS).is_err());
}

#[test]
fn installed_native_failure_reaps_server() {
    let data = installed_builtins();
    let mut session = yinz_server::plugin_testing::BuiltinSession::new(data.path(), &[]).unwrap();
    let diagnostics = session.diagnostics();
    let error = session
        .call(
            "fixture",
            serde_json::json!({"files":{},"commands":{"bad":"exit 1"}}),
        )
        .unwrap_err();
    assert!(format!("{error:#}").contains("RunCommands"));
    session.shutdown().unwrap();
    assert_server_gone(&diagnostics);

    let mut session = yinz_server::plugin_testing::BuiltinSession::new(data.path(), &[]).unwrap();
    session.call("start", serde_json::json!({})).unwrap();
    let diagnostics = session.diagnostics();
    for path in ["./guest.scm", "yinz:unknown", "git:repo"] {
        assert!(session
            .call("load", serde_json::json!({"path":path}))
            .is_err());
    }
    drop(session);
    assert_server_gone(&diagnostics);
}

#[test]
fn installed_integration_failure_and_timeout_reap_the_owned_session() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("cleanup.integration.test.scm");
    for (body, failure) in [
        (r#"(error "intentional failure")"#, "intentional failure"),
        ("(let loop () (loop))", "deadline"),
        (
            r#"(yinz-log (make-string 65536 #\x)) (error "large output failure")"#,
            "large output failure",
        ),
    ] {
        std::fs::write(
            &path,
            format!(r#"(test "cleanup" (lambda () (test-session "start") {body}))"#),
        )
        .unwrap();
        let report = yinz_server::plugin_testing::run(
            &yinz_integration_tests::test_env::init().join("data"),
            &path,
            &PluginTestOptions {
                // Discovery and server startup must finish under parallel suite load.
                timeout_ms: 30_000,
                ..Default::default()
            },
            None,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(!report.passed(), "{report:#?}");
        assert_eq!(report.tests.len(), 1, "{report:#?}");
        assert_eq!(
            report.tests[0].name, "cleanup",
            "case execution must follow discovery: {report:#?}"
        );
        assert!(
            report.tests[0]
                .error
                .as_deref()
                .is_some_and(|error| error.contains(failure)),
            "expected case failure {failure}: {report:#?}"
        );
        assert!(
            report.tests[0].output.contains("owned server pid: "),
            "{report:#?}"
        );
        assert!(
            report.tests[0].output.len() <= 32 * 1024,
            "output stays bounded: {report:#?}"
        );
        assert_server_gone(&report.tests[0].output);
        // The runner's result follows shutdown and waitpid. A teardown failure is reported
        // separately and cannot turn the original failure into a successful cleanup.
        assert!(
            !report.tests[0].error.as_ref().unwrap().contains("cleanup:"),
            "{report:#?}"
        );
    }
}

#[test]
fn installed_integration_discovery_failure_has_no_owned_server() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("discovery.integration.test.scm");
    std::fs::write(&path, r#"(error "controlled discovery failure")"#).unwrap();
    let report = yinz_server::plugin_testing::run(
        &yinz_integration_tests::test_env::init().join("data"),
        &path,
        &PluginTestOptions::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(report.tests.len(), 1, "{report:#?}");
    let test = &report.tests[0];
    assert_eq!(
        Path::new(&test.name),
        path.canonicalize().unwrap(),
        "{report:#?}"
    );
    assert!(
        test.error
            .as_deref()
            .is_some_and(|error| error.contains("controlled discovery failure")),
        "{report:#?}"
    );
    assert!(
        !test.output.contains("owned server pid:"),
        "discovery must not claim to own a server: {report:#?}"
    );
}

#[test]
fn installed_controller_routes_input_enforces_permissions_and_isolates_storage() {
    let root = tempfile::tempdir().unwrap();
    let plugin = root
        .path()
        .canonicalize()
        .unwrap()
        .join("echo 日本 #?%23%2523.scm");
    let target = url::Url::from_file_path(&plugin).unwrap().to_string();
    std::fs::write(&plugin, r#"
(yinz-declare-pane)
(define target "TARGET_URL")
(define text "ready")
(define (load configuration)
  (yinz-then (yinz-wait-for-permissions '("ReadCliPipes" "PluginData")) (lambda (_)
    (yinz-command (hash "Subscribe" '("Key")))
    (yinz-data-define json-null (hash "name" "fixture" "version" 1 "attrs"
      (list (hash "name" "value" "kind" "Text" "required" #t "indexed" #f "full_text" #f "unique" #f "default" json-null))))
    (yinz-data-apply json-null (list (hash "Put" (hash "entity" "fixture" "uid" "url"
      "values" (list (list "value" (hash "Text" target))) "expect_rev" json-null))))
    (define refusal (with-handler %async-error
      (yinz-command (hash "RunCommand" (list '("/usr/bin/true") (hash) "" (hash) 64 json-null))) #f))
    (unless (and (string? refusal) (string-contains? refusal "'RunCommand' requires 'RunCommands'"))
      (error "permission bypass"))
    (yinz-log "permission denied as expected")
    (yinz-request-render))))
(define (update event)
  (if (and (hash? event) (hash-contains? event "Key")
           (hash? (hash-ref (hash-ref event "Key") "bare_key")))
      (begin (set! text (string-append text (hash-ref (hash-ref (hash-ref event "Key") "bare_key") "Char"))) #t) #f))
(define (pipe message)
  (define source (hash-ref message "source"))
  (when (and (hash? source) (hash-contains? source "Cli"))
    (define id (hash-ref source "Cli"))
    (yinz-command (hash "CliPipeOutput" (list id (yinz-json-string (hash "echo" (hash-ref message "payload") "url" target)))))
    (yinz-command (hash "UnblockCliPipeInput" id))) #f)
(define (render rows columns) (string-append text " size=" (number->string rows) "x" (number->string columns)))
"#.replace("TARGET_URL", &target)).unwrap();
    let path = root.path().join("echo.integration.test.scm");
    std::fs::write(&path, r#"
(define target "TARGET_URL")
(define encoded-path "./echo%20%E6%97%A5%E6%9C%AC%20%23%3F%2523%252523.scm")
(define pane-target "PANE_TARGET")
(define (size)
  (define parts (split-many (test-session "screen") "size="))
  (and (pair? (cdr parts))
    (let scan ([characters (string->list (cadr parts))] [result '()])
      (if (and (pair? characters) (member (car characters) (string->list "0123456789x")))
          (scan (cdr characters) (cons (car characters) result))
          (and (pair? result) (list->string (reverse result)))))))
(for-each (lambda (name)
  (test name (hash "grants" '("ReadCliPipes" "PluginData")) (lambda ()
    (assert-throws (lambda () (test-session "fixture" (hash "files" (hash) "commands" (hash "forbidden" "exit 0")))) "RunCommands")
    (test-session "start")
    (assert-throws (lambda () (test-wait-for "bounded frozen clock" (lambda () #f) 20)) "timed out")
    (assert-equal (yinz-now-ms) 0) (assert-equal (yinz-wall-clock-ms) 0)
    (test-wait-for-text "yinz-test>")
    (assert-equal (test-session "catalog") '())
    (test-session "text" "printf 'terminal-%s' 'input' ") (test-session "key" "Enter")
    (test-wait-for-text "terminal-input")
    (test-session "load" (hash "path" encoded-path)) (test-wait-for-text "ready size=")
    (test-wait-for "encoded URL identifies the loaded pane" (lambda ()
      (not (null? (filter (lambda (pane) (equal? (%async-get pane "plugin_url" #f) pane-target)) (test-session "panes"))))))
    (test-session "text" "xy") (test-wait-for-text "readyxy")
    (define before (size))
    (test-session "resize" (hash "rows" 35 "columns" 100))
    (test-wait-for "resize reaches plugin" (lambda () (define after (size)) (and after (not (equal? after before)))))
    (assert-equal (yinz-json-parse (test-session "pipe" (hash "name" "echo" "payload" "payload" "plugin" target)))
                  (hash "echo" "payload" "url" target))
    (define data (test-session "data" (hash "plugin" target "entity" "fixture")))
    (assert-equal (length (hash-ref data "rows")) 1)
    (define value-index (- (length (hash-ref data "columns")) (length (member "value" (hash-ref data "columns")))))
    (assert-equal (list-ref (car (hash-ref data "rows")) value-index) (hash "Text" target))
    (test-wait-for "permission denial logged" (lambda () (string-contains? (test-session "logs") "permission denied as expected")))
    (assert (not (null? (filter (lambda (entity) (equal? (hash-ref (hash-ref entity "def") "name") "fixture")) (test-session "catalog")))))
    (test-session "reload" target) (test-wait-for-text "ready size=")
    (assert (not (string-contains? (test-session "screen") "readyxy"))))))
  '("first isolated case" "second isolated case"))
"#.replace("TARGET_URL", &target)
    .replace("\"PANE_TARGET\"", &serde_json::to_string(&format!("file:{}", plugin.display())).unwrap())).unwrap();
    let report = yinz_server::plugin_testing::run(
        &yinz_integration_tests::test_env::init().join("data"),
        &path,
        &Default::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
}

#[test]
fn installed_async_plugin_api_returns_results_and_cancels_while_input_continues() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("sample.scm"), "(void)").unwrap();
    std::fs::write(root.path().join("sample.integration.test.scm"),r#"(test "counts keys" (lambda () (test-session "start") (test-wait-for-text "yinz-test>"))) (test "excluded" (lambda () (assert #f)))"#).unwrap();
    std::fs::write(
        root.path().join("hanging.test.scm"),
        r#"(test "loop" (lambda () (let loop () (loop))))"#,
    )
    .unwrap();
    std::fs::write(
        root.path().join("caller.scm"),
        r#"
(yinz-declare-pane)
(define status "starting") (define pending #f)
(define (load configuration)
  (yinz-then (yinz-wait-for-permissions '("AuthorPlugins" "RunActionsAsUser")) (lambda (_)
    (yinz-command (hash "Subscribe" '("Key")))
    (yinz-then (yinz-catch (yinz-test-plugin "shared-test" (hash "kind" "integration")) (lambda (failure) (yinz-log (string-append "API_BUILTIN " failure)))) (lambda (_)
    (yinz-then (yinz-test-plugin "sample" (hash "kind" "integration" "filter" "counts keys")) (lambda (report)
      (yinz-log (string-append "API_REPORT " (yinz-json-string report)))
      (yinz-then (yinz-test-plugin "sample" (hash "kind" "integration" "filter" "NoSuchSharedCase")) (lambda (miss)
      (yinz-log (string-append "API_MISS " (yinz-json-string miss)))
      (set! pending (yinz-test-plugin "hanging.test.scm" (hash "kind" "unit")))
      (set! status "test running; press c to cancel") (yinz-request-render)
      (yinz-then (yinz-catch (yinz-then pending (lambda (_) (set! status "unexpected completion")))
          (lambda (failure) (set! status (string-append "cancelled: " failure))))
        (lambda (_) (yinz-request-render))))))))))))
(define (update event)
  (if (and (hash? event) (hash-contains? event "Key"))
      (begin (when pending (yinz-cancel! pending)) #t) #f))
(define (render rows columns) status)
"#,
    )
    .unwrap();
    let path = root.path().join("api.integration.test.scm");
    std::fs::write(
        &path,
        r#"
(test "async API agrees and stays responsive" (hash "grants" '("AuthorPlugins" "RunActionsAsUser")) (lambda ()
  (test-session "start") (test-session "load" (hash "path" "./caller.scm"))
  (test-wait-for-text "test running; press c")
  (assert (string-contains? (test-session "logs") "yinz:shared-test has no installed tests"))
  (define line (trim (car (split-many (car (reverse (split-many (test-session "logs") "API_REPORT "))) "\n"))))
  (define report (yinz-json-parse line))
  (assert-equal (length (hash-ref report "tests")) 1)
  (define result (car (hash-ref report "tests")))
  (assert-equal (hash-ref result "kind") "integration") (assert-equal (hash-ref result "status") "passed")
  (assert-equal (hash-ref result "name") "counts keys")
  (define miss (yinz-json-parse (trim (car (split-many (car (reverse (split-many (test-session "logs") "API_MISS "))) "\n")))))
  (assert-equal (length (hash-ref miss "tests")) 1)
  (define failed (car (hash-ref miss "tests")))
  (assert-equal (hash-ref failed "name") "discovery")
  (assert-equal (hash-ref failed "kind") "integration")
  (assert-equal (hash-ref failed "status") "failed")
  (assert-equal (hash-ref failed "error") "no matching tests")
  (test-session "key" "c") (test-wait-for-text "cancelled:")))
"#,
    )
    .unwrap();
    let report = yinz_server::plugin_testing::run(
        &yinz_integration_tests::test_env::init().join("data"),
        &path,
        &Default::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
}

fn assert_server_gone(output: &str) {
    let pid = output
        .split("owned server pid: ")
        .nth(1)
        .unwrap_or_else(|| panic!("owned server diagnostic missing from full output:\n{output}"))
        .lines()
        .next()
        .unwrap();
    assert!(
        !std::process::Command::new("/bin/sh")
            .args(["-c", "kill -0 \"$1\" 2>/dev/null", "test-server", pid])
            .status()
            .unwrap()
            .success(),
        "owned server {pid} still exists"
    );
}

#[test]
fn installed_integration_server_crash_is_a_failure_and_is_reaped() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("crash.scm"),
        r#"
(define (load configuration)
  (yinz-then (yinz-wait-for-permissions '("RunCommands")) (lambda (_)
    (yinz-run-command (hash "command" '("crash-server"))))))
"#,
    )
    .unwrap();
    let path = root.path().join("crash.integration.test.scm");
    std::fs::write(
        &path,
        r#"
(test "server crash" (hash "grants" '("RunCommands")) (lambda ()
  (test-session "fixture" (hash "files" (hash) "commands" (hash "crash-server" "kill -KILL \"$PPID\"")))
  (test-session "start") (test-session "load" (hash "path" "./crash.scm"))
  (test-wait-for-text "never rendered")))
"#,
    )
    .unwrap();
    let report = yinz_server::plugin_testing::run(
        &yinz_integration_tests::test_env::init().join("data"),
        &path,
        &PluginTestOptions::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(!report.passed(), "{report:#?}");
    assert_eq!(report.tests.len(), 1, "{report:#?}");
    assert_eq!(report.tests[0].name, "server crash", "{report:#?}");
    assert!(
        report.tests[0]
            .error
            .as_deref()
            .is_some_and(|error| error.contains("cleanup:")),
        "server death must be reported during cleanup: {report:#?}"
    );
    assert!(
        report.tests[0].error.as_ref().unwrap().contains("signal"),
        "{report:#?}"
    );
    assert_server_gone(&report.tests[0].output);
}

#[test]
fn installed_cli_reports_no_builtin_tests_without_a_configured_plugin_directory() {
    assert_installed_cli_reports_no_builtin_tests(false);
}

#[test]
fn installed_cli_rejects_builtin_despite_a_manifest_alias() {
    assert_installed_cli_reports_no_builtin_tests(true);
}

fn assert_installed_cli_reports_no_builtin_tests(with_manifest_alias: bool) {
    let root = tempfile::tempdir().unwrap();
    yinz_steel_builtins::install(
        &yinz_steel_builtins::asset_dir(),
        &root.path().join("data/yinz"),
    )
    .unwrap();
    let binary = root.path().join("yinz");
    std::fs::copy(yinz_server::plugin_testing::binary().unwrap(), &binary).unwrap();
    let config = root.path().join("config.kdl");
    if with_manifest_alias {
        let manifest = root.path().join("plugin.kdl");
        std::fs::write(&manifest, "runner \"exec\"\ncommand \"./yinz\"\n").unwrap();
        let url = url::Url::from_file_path(&manifest).unwrap();
        std::fs::write(
            &config,
            format!("plugins {{ shared-test location=\"{url}\"; }}\n"),
        )
        .unwrap();
    }
    for kind in ["unit", "integration", "all"] {
        let mut command = std::process::Command::new(&binary);
        if with_manifest_alias {
            command.arg("--config").arg(&config);
        }
        let result = command
            .arg("--data-dir")
            .arg(root.path().join("data/yinz"))
            .args([
                "plugins",
                "test",
                "shared-test",
                "--kind",
                kind,
                "--filter",
                "counts keys",
                "--json",
            ])
            .current_dir(root.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root.path())
            .env("XDG_CONFIG_HOME", root.path().join("config"))
            .env("XDG_DATA_HOME", root.path().join("data"))
            .env("XDG_CACHE_HOME", root.path().join("cache"))
            .env("TMPDIR", root.path())
            .output()
            .unwrap();
        assert!(!result.status.success());
        let output = format!(
            "{}{}",
            String::from_utf8_lossy(&result.stderr),
            String::from_utf8_lossy(&result.stdout)
        );
        assert!(
            output.contains("yinz:shared-test has no installed tests")
                && output.contains("docs/PLUGIN_TESTING.md"),
            "{kind}: {output}"
        );
    }
}

#[test]
fn installed_session_rpc_uses_real_headless_routing_storage_and_caller_identity() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("service.scm"),
        r#"
(define (load configuration)
  (yinz-then (yinz-wait-for-permissions '("PluginData" "MessageAndLaunchOtherPlugins")) (lambda (_)
    (yinz-data-define json-null (hash "name" "rpc_rows" "version" 1 "attrs"
      (list (hash "name" "value" "kind" "Text" "required" #t "indexed" #f "full_text" #f "unique" #f "default" json-null))))
    (yinz-rpc-handle "echo" (lambda (payload call)
      (when (equal? payload "fail") (error "fixture RPC failure"))
      (yinz-data-apply json-null (list (hash "Put" (hash "entity" "rpc_rows" "uid" "last"
        "values" (list (list "value" (hash "Text" payload))) "expect_rev" json-null))))
      (hash "echo" payload "source" (%async-get (hash-ref call "source") "Plugin" json-null))))
    (yinz-log "RPC_SERVICE_READY"))))
"#,
    )
    .unwrap();
    let path = root.path().join("rpc.integration.test.scm");
    std::fs::write(&path,r#"
(test "headless RPC uses authenticated callers and persists its result"
  (hash "grants" '("ReadCliPipes" "MessageAndLaunchOtherPlugins" "PluginData")) (lambda ()
    (test-session "start" (hash "backgroundPlugins" '("./service.scm")))
    (test-wait-for "headless RPC ready" (lambda () (string-contains? (test-session "logs") "RPC_SERVICE_READY")))
    (define reply (test-session "rpc" (hash "plugin" "./service.scm" "name" "echo" "payload" "hello" "timeoutMs" 10000)))
    (assert-equal (hash-ref reply "echo") "hello") (assert (number? (hash-ref reply "source")))
    (assert-equal (length (hash-ref (test-session "data" (hash "plugin" "./service.scm" "entity" "rpc_rows")) "rows")) 1)
    (assert-throws (lambda () (test-session "rpc" (hash "plugin" "./service.scm" "name" "echo" "payload" "fail" "timeoutMs" 10000))) "fixture RPC failure")))
"#).unwrap();
    let report = yinz_server::plugin_testing::run(
        &yinz_integration_tests::test_env::init().join("data"),
        &path,
        &Default::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
}

#[test]
fn installed_palette_uses_real_keyboard_discovery_and_execution() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("palette.scm"),
        r#"
(define (load configuration)
  (yinz-then (yinz-wait-for-permissions '("ReadApplicationState")) (lambda (_)
    (yinz-palette-register "static-fixture" "Static fixture"
      (list (hash "id" "static" "label" "Unique static fixture action" "aliases" '("static-keyword")
        "run" (lambda (values context) (yinz-log "STATIC_EXECUTED") json-null))))
    (yinz-palette-register "function-fixture" "Function fixture" (lambda (query context)
      (if (string-contains? query "dynamic-keyword")
          (list (hash "id" "dynamic" "label" "Unique dynamic fixture action"
            "run" (lambda (values context) (yinz-log "DYNAMIC_EXECUTED") json-null))) '())))
    (yinz-log "PALETTE_REGISTERED"))))
"#,
    )
    .unwrap();
    let path = root.path().join("palette.integration.test.scm");
    std::fs::write(
        &path,
        r#"
(test "real palette input" (hash "grants" '("ReadApplicationState")) (lambda ()
  (test-session "start" (hash "backgroundPlugins" '("./palette.scm")))
  (test-wait-for "palette registration" (lambda () (string-contains? (test-session "logs") "PALETTE_REGISTERED")))
  (for-each (lambda (entry)
    (define query (car entry)) (define label (cadr entry)) (define marker (caddr entry))
    (test-session "key" "Ctrl Alt p") (test-session "text" query)
    ;; Static actions are visible before the typed query has rendered.
    (test-wait-for "filtered palette action" (lambda ()
      (define screen (test-session "screen"))
      (and (string-contains? screen query) (string-contains? screen label))))
    (assert (not (string-contains? (test-session "logs") marker)))
    (test-session "key" "Enter")
    (test-wait-for "palette action executed" (lambda () (string-contains? (test-session "logs") marker)))
    ;; The callback logs before the screen receives its close reply.
    (test-wait-for "palette closed" (lambda () (not (string-contains? (test-session "screen") query)))))
    '(("static-keyword" "Unique static fixture action" "STATIC_EXECUTED")
      ("dynamic-keyword" "Unique dynamic fixture action" "DYNAMIC_EXECUTED")))))
"#,
    )
    .unwrap();
    let report = yinz_server::plugin_testing::run(
        &yinz_integration_tests::test_env::init().join("data"),
        &path,
        &Default::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
}

#[test]
fn installed_headless_lifecycle_exercises_the_permission_modal() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("background.scm"),
        r#"
(define (load configuration)
  (yinz-then (yinz-wait-for-permissions '("ReadApplicationState")) (lambda (_) (yinz-log "HEADLESS_READY"))))
"#,
    )
    .unwrap();
    let path = root.path().join("background.integration.test.scm");
    std::fs::write(&path, r#"
(define (focused-terminals)
  (filter (lambda (pane) (and (not (hash-ref pane "is_plugin")) (hash-ref pane "is_focused"))) (test-session "panes")))
(define (plugin-status path) (car (hash-ref (test-session "status" path) "plugins")))
;; The plugin declares no pane, so the pane manifest never lists a plugin: not visible, not
;; parked. The manifest is live, since it lists the focused terminal.
(define (assert-no-plugin-panes)
  (assert-equal (filter (lambda (pane) (hash-ref pane "is_plugin")) (test-session "panes")) '()))
(test "headless start and stop" (hash "grants" '("ReadApplicationState")) (lambda ()
  (test-session "start" (hash "autoGrantPermissions" #f))
  (test-wait-for-text "yinz-test>")
  (test-wait-for "focused terminal metadata" (lambda () (pair? (focused-terminals))))
  (define terminal (car (focused-terminals))) (assert terminal)
  (define first (test-session "load" (hash "path" "./background.scm" "headless" #t "configuration" (hash "shared" "true"))))
  (assert first) (define id (hash-ref (car (hash-ref first "plugins")) "id"))
  (assert-equal (hash-ref (car (hash-ref (test-session "load" (hash "path" "./background.scm" "headless" #t "configuration" (hash "shared" "true"))) "plugins")) "id") id)
  (test-wait-for-text "Plugin permissions")
  (assert-equal (hash-ref (plugin-status "./background.scm") "state") "awaiting_permission")
  (test-session "key" "Tab") (test-session "key" "Enter")
  (test-wait-for "permission promise settles" (lambda () (string-contains? (test-session "logs") "HEADLESS_READY")))
  (assert-equal (hash-ref (plugin-status "./background.scm") "state") "running")
  (assert-equal (hash-ref (plugin-status "./background.scm") "pane") #f)
  (assert-no-plugin-panes)
  (define target (string-append "plugin_" (number->string id)))
  (assert-equal (hash-ref (car (hash-ref (test-session "reload" target) "plugins")) "id") id)
  (test-wait-for "replacement available" (lambda () (equal? (hash-ref (plugin-status target) "state") "running")))
  (assert-equal (hash-ref (car (focused-terminals)) "id") (hash-ref terminal "id"))
  (assert-equal (length (filter (lambda (pane) (not (hash-ref pane "is_plugin"))) (test-session "panes"))) 1)
  (assert-no-plugin-panes)
  (assert-equal (hash-ref (car (hash-ref (test-session "stop" target) "plugins")) "state") "stopped")
  (assert-equal (hash-ref (test-session "status" "./background.scm") "plugins") '())
  (assert-throws (lambda () (test-session "reload" "./background.scm")) "not loaded; use plugins start")))
"#).unwrap();
    let report = yinz_server::plugin_testing::run(
        &yinz_integration_tests::test_env::init().join("data"),
        &path,
        &Default::default(),
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
}

/// The SDK guide presents this hook as ready to bind, so run it as an ordinary file plugin:
/// mocked unit tests do not enforce the permission that its notification needs.
#[test]
fn sdk_guide_agent_waiting_hook_notifies_after_approval() {
    let guide = include_str!("../../docs/PLUGIN_SDK.md");
    let (_, section) = guide.split_once("\n### Headless hooks\n").unwrap();
    let (_, example) = section.split_once("```scheme\n").unwrap();
    let (example, _) = example.split_once("```\n").unwrap();
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("agent-waiting.scm"), example).unwrap();
    let path = root.path().join("agent-waiting.integration.test.scm");
    std::fs::write(&path, r#"
(test "the firing that loads the hook notifies once approved" (hash "grants" '("RunCommands")) (lambda ()
  (test-session "start" (hash "rows" 30 "columns" 120 "hooks" (hash "agent_waiting" "./agent-waiting.scm")))
  (test-wait-for-text "yinz-test>")
  (define (terminals) (filter (lambda (pane) (not (hash-ref pane "is_plugin"))) (test-session "panes")))
  (test-wait-for "terminal pane" (lambda () (pair? (terminals))))
  (define pane (hash "Terminal" (hash-ref (car (terminals)) "id")))
  (define (report hook) (test-session "report" (hash "pane" pane "kind" "codex" "hook" hook)))
  (report (hash "hook_event_name" "SessionStart" "session_id" "guide" "source" "startup"))
  (report (hash "hook_event_name" "PermissionRequest" "session_id" "guide" "turn_id" "turn"
    "tool_name" "Bash" "tool_input" (hash "command" "true")))
  (test-wait-for-text "Plugin permissions")
  (assert (not (string-contains? (test-session "screen") "is waiting for you")))
  (test-session "key" "Down")
  (test-session "key" "Enter")
  (test-wait-for-text "is waiting for you")))
"#).unwrap();
    let report = yinz_server::plugin_testing::run(
        &yinz_integration_tests::test_env::init().join("data"),
        &path,
        &PluginTestOptions {
            kind: PluginTestKind::Integration,
            ..Default::default()
        },
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.tests.len() == 1 && report.passed(), "{report:#?}");
}

fn table_config(root: &std::path::Path) -> String {
    let table = yinz_integration_tests::test_env::stage_example(root, "palette-table");
    format!(
        r#"load_plugins clear-defaults=true {{ "file:{}" {{ shared true; }}; }}
keybinds {{ normal {{ bind "Ctrl Alt p" {{ ToggleCommandPalette; }}; }}; }}"#,
        table.display()
    )
}

#[test]
fn external_fixture_palette_table_wraps_and_opens_original_action() {
    use yinz_integration_tests::{keys, TestRunner, TERMINAL_SIZE};
    let root = tempfile::tempdir().unwrap();
    let mut size = TERMINAL_SIZE;
    size.rows = 35;
    size.cols = 100;
    let mut session = TestRunner::new(size)
        .with_config(&table_config(root.path()))
        .start();
    session.expect_pty_spawn().output(b"SHELL READY");
    session.wait_until("shell ready", |grid| grid.contains("SHELL READY"));
    session.send_stdin(b"\x1b[112;7u");
    session.send_stdin(b"Table example");
    session.wait_until("table provider", |grid| grid.contains("Open table example"));
    session.send_stdin(&keys::ENTER);
    session.wait_until("wrapped table", |grid| {
        ["Subject", "Submitter", "Unicode 雪", "…", "Jump to number"]
            .iter()
            .all(|text| grid.contains(text))
    });
    session.send_stdin(&keys::ENTER);
    session.wait_until("original action", |grid| {
        grid.contains("Opened the original table action.")
    });
    session.send_stdin(&keys::ESC);
    session.wait_until("back to table", |grid| grid.contains("Jump to number"));
    session.send_stdin(b"\x1b[B\r");
    session.wait_until("full width action", |grid| {
        grid.contains("An ordinary full-width action in a table view.")
    });
    session.quit();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod manifest {
    use super::assert_server_gone;
    use std::{
        fs,
        path::PathBuf,
        process::Command,
        time::{Duration, Instant},
    };
    use yinz_integration_tests::{LayoutInfo, TestRunner, TERMINAL_SIZE};
    use yinz_types::authoring::PluginTestReport;

    const SUITE: &str = r#"
(test "keyboard" (hash "grants" '(GRANTS)) (lambda ()
  (test-session "start")
  (test-session "load" (hash "path" "./plugin.kdl"))
  (test-wait-for-text "size demo;")
  (test-session "key" "x")
  (test-wait-for-text "size demo edited;")
  FINISH))
"#;
    const CUSTOM: &str =
        "runner \"local\"\nentrypoint \"entry.data\"\npane\npermissions \"ReadApplicationState\"\n";
    struct Fixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
        started: Instant,
    }
    impl Fixture {
        fn new(custom: bool) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap().join("demo");
            fs::create_dir(&root).unwrap();
            fs::copy(
                std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap(),
                root.join("peer"),
            )
            .unwrap();
            fs::write(root.join("entry.data"), "input").unwrap();
            fs::write(
                root.join("plugin.kdl"),
                if custom {
                    CUSTOM
                } else {
                    "runner \"exec\"\ncommand \"./peer\" \"manifest-test-exec\" \"demo\"\npane\n"
                },
            )
            .unwrap();
            let fixture = Self {
                _temp: temp,
                root,
                started: Instant::now(),
            };
            fixture.suite(
                if custom {
                    ""
                } else {
                    r#""ReadApplicationState""#
                },
                "#t",
            );
            fixture
        }
        fn suite(&self, grants: &str, finish: &str) {
            fs::write(
                self.root.join("smoke.integration.test.scm"),
                SUITE.replace("GRANTS", grants).replace("FINISH", finish),
            )
            .unwrap();
        }
        fn config(&self) -> String {
            format!(
                r#"user_plugin_dir "{}"
plugin_runners {{
    local "peer" "manifest-test-custom" "demo" "$literal *" {{
        env {{
            PATH "{}"
            SELECTED "explicit value"
        }}
    }}
    unrelated "unavailable" {{ env {{ UNRELATED "secret"; }}; }}
}}
"#,
                self.root.parent().unwrap().display(),
                self.root.display()
            )
        }
        fn cli(&self, args: &[&str], config: &str, success: bool) -> PluginTestReport {
            let dir = self.root.parent().unwrap();
            fs::write(dir.join("config.kdl"), config).unwrap();
            let result = Command::new(yinz_server::plugin_testing::binary().unwrap())
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", dir)
                .env("UNRELATED", "ambient")
                .current_dir(dir)
                .arg("--data-dir")
                .arg(yinz_integration_tests::test_env::init().join("data"))
                .arg("--config-dir")
                .arg(dir)
                .args(["plugins", "test", "--json"])
                .args(args)
                .output()
                .unwrap();
            let report: PluginTestReport = serde_json::from_slice(&result.stdout)
                .unwrap_or_else(|e| panic!("{e}: {result:?}"));
            assert_eq!(result.status.success(), success, "{report:#?} {result:?}");
            assert_eq!(report.passed(), success, "{report:#?}");
            report
        }
        fn group(&self) -> [i32; 3] {
            let text = fs::read_to_string(self.root.join("group")).unwrap();
            let [leader, child, group] = text
                .split_whitespace()
                .map(|p| p.parse().unwrap())
                .collect::<Vec<i32>>()
                .try_into()
                .unwrap();
            assert!(leader > 1 && child > 1 && child != leader && leader == group);
            [leader, child, group]
        }
        fn live(&self) -> Vec<(i32, i32)> {
            let [leader, child, group] = self.group();
            // ps reports orphan zombies until the system reaper collects them.
            let out = Command::new("ps")
                .args(["-A", "-o", "pid=,pgid=,stat="])
                .output()
                .unwrap();
            assert!(out.status.success());
            let mut saw_self = false;
            let mut live = Vec::new();
            for line in String::from_utf8(out.stdout).unwrap().lines() {
                let mut fields = line.split_whitespace();
                let pid: i32 = fields.next().unwrap().parse().unwrap();
                let pgid: i32 = fields.next().unwrap().parse().unwrap();
                saw_self |= pid == std::process::id() as i32;
                if (pid == leader || pid == child || pgid == group)
                    && !fields.next().unwrap().starts_with('Z')
                {
                    live.push((pid, pgid));
                }
            }
            assert!(saw_self);
            live
        }
        fn retired(&self) {
            let end = Instant::now() + Duration::from_secs(15);
            loop {
                let live = self.live();
                assert!(
                    self.started.elapsed() < Duration::from_secs(110),
                    "fixture alarm could mask failed cleanup"
                );
                if live.is_empty() {
                    break;
                }
                assert!(Instant::now() < end, "runner group still active: {live:?}");
            }
            fs::remove_file(self.root.join("group")).unwrap();
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if self.root.join("group").exists() {
                // On test failure clean up only a member still in the recorded private group.
                let [leader, child, group] = self.group();
                for (pid, pgid) in self.live() {
                    if pgid == group && [leader, child].contains(&pid) {
                        let _ = nix::sys::signal::kill(
                            nix::unistd::Pid::from_raw(pid),
                            nix::sys::signal::Signal::SIGKILL,
                        );
                    }
                }
            }
        }
    }
    #[test]
    fn literal_manifest_location_survives_launch_and_status() {
        let mut f = Fixture::new(false);
        let parent = f.root.parent().unwrap();
        let literal = parent.join("$TERM");
        let expanded = parent.join("xterm-256color");
        fs::rename(&f.root, &literal).unwrap();
        f.root = literal;
        fs::create_dir(&expanded).unwrap();
        fs::copy(f.root.join("peer"), expanded.join("peer")).unwrap();
        fs::write(
            expanded.join("plugin.kdl"),
            "runner \"exec\"\ncommand \"./peer\" \"manifest-pane\" \"decoy\"\npane\n",
        )
        .unwrap();
        let url = url::Url::from_file_path(f.root.join("plugin.kdl")).unwrap();
        for target in ["./plugin.kdl", url.as_str()] {
            let suite = SUITE
                .replace("GRANTS", "")
                .replace("./plugin.kdl", target)
                .replace(
                    "FINISH",
                    &format!(
                        r#"(assert-equal (hash-ref (car (hash-ref (test-session "status" "{target}") "plugins")) "location") "{url}")"#
                    ),
                );
            fs::write(f.root.join("smoke.integration.test.scm"), suite).unwrap();
            f.cli(&["--file", "$TERM/plugin.kdl"], "", true);
            assert!(!expanded.join("calls").exists());
            f.retired();
        }
    }

    #[test]
    fn manifest_runner_session_initializes_and_reaps_named_workers() {
        use nix::{errno::Errno, sys::signal::killpg, unistd::Pid};

        let f = Fixture::new(false);
        fs::write(
            f.root.join("plugin.kdl"),
            r#"runner "exec"
command "./peer" "manifest-names-workers" "demo"
pane
workers "first" "second"
"#,
        )
        .unwrap();
        fs::write(f.root.join("names.json"), r#"["first","second"]"#).unwrap();
        // Parent Load and render can only succeed after both worker initializations.
        fs::write(
            f.root.join("smoke.integration.test.scm"),
            r#"(test "workers" (hash "grants" '()) (lambda ()
  (test-session "start")
  (test-session "load" (hash "path" "./plugin.kdl"))
  (test-wait-for-text "size demo")))"#,
        )
        .unwrap();
        let report = f.cli(&["demo"], &f.config(), true);
        assert_eq!(report.tests.len(), 1);
        assert_eq!(report.tests[0].name, "workers");
        let calls = fs::read_to_string(f.root.join("calls")).unwrap();
        assert!(calls.lines().any(|line| line == "names"), "{calls}");
        let mut workers = Vec::new();
        for entry in fs::read_dir(&f.root).unwrap() {
            let entry = entry.unwrap();
            if !entry.file_name().to_string_lossy().starts_with("worker-") {
                continue;
            }
            let log = fs::read_to_string(entry.path()).unwrap();
            let header = log.lines().next().unwrap();
            let (name, pid) = header
                .strip_prefix("worker ")
                .unwrap()
                .split_once(' ')
                .unwrap();
            let pid = Pid::from_raw(pid.parse().unwrap());
            assert!(pid.as_raw() > 1);
            assert_eq!(killpg(pid, None), Err(Errno::ESRCH), "{log}");
            workers.push(name.to_owned());
        }
        workers.sort();
        assert_eq!(workers, ["first", "second"]);
    }

    #[test]
    fn cli_real_key_and_assertion_cleanup() {
        for custom in [false, true] {
            let f = Fixture::new(custom);
            for args in [&["demo"][..], &["--file", "demo/plugin.kdl"]] {
                let report = f.cli(args, &f.config(), true);
                assert_eq!(report.tests.len(), 1);
                assert_eq!(report.tests[0].name, "keyboard");
                f.retired();
            }
            f.suite("", r#"(assert #f "intentional manifest failure")"#);
            let report = f.cli(&["demo"], &f.config(), false);
            let case = &report.tests[0];
            assert!(
                case.error
                    .as_ref()
                    .unwrap()
                    .contains("intentional manifest failure"),
                "{report:?}"
            );
            assert!(
                case.output.contains("recent screen:") && case.output.contains("size demo edited;"),
                "{report:?}"
            );
            assert_server_gone(&case.output);
            f.retired();
        }
    }
    #[test]
    fn duplicate_case_failure_identifies_the_manifest_suite() {
        let f = Fixture::new(false);
        fs::write(
            f.root.join("other.integration.test.scm"),
            r#"(test "keyboard" (lambda () (assert #f "other failure")))
               (test "unrelated" (lambda () #t))"#,
        )
        .unwrap();
        let report = f.cli(&["demo", "--filter", "keyboard"], &f.config(), false);
        let [failed, passed] = report.tests.as_slice() else {
            panic!("expected two matching cases: {report:?}");
        };
        assert_eq!(failed.name, "keyboard");
        assert_eq!(passed.name, "keyboard");
        assert_eq!(passed.status, "passed");
        assert_eq!(failed.status, "failed");
        let error = failed.error.as_deref().unwrap();
        assert!(error.starts_with("other.integration.test.scm: "), "{error}");
        assert!(error.contains("other failure"), "{error}");
        f.retired();
    }

    #[test]
    fn directory_keeps_nested_steel_units() {
        let f = Fixture::new(true);
        fs::create_dir(f.root.join("nested")).unwrap();
        fs::write(
            f.root.join("nested/other.test.scm"),
            r#"(test "nested" (lambda () (error "nested failure")))"#,
        )
        .unwrap();
        fs::write(
            f.root.join("helper.test.scm"),
            r#"(test "helper" (lambda () #t))"#,
        )
        .unwrap();
        for (args, names, success) in [
            (
                &["--file", "demo"][..],
                vec!["helper", "nested", "keyboard"],
                false,
            ),
            (
                &["--file", "demo", "--kind", "unit"],
                vec!["helper", "nested"],
                false,
            ),
            (
                &["--file", "demo", "--kind", "integration"],
                vec!["keyboard"],
                true,
            ),
            (&["demo"], vec!["keyboard"], true),
            (&["--file", "demo/plugin.kdl"], vec!["keyboard"], true),
        ] {
            let report = f.cli(args, &f.config(), success);
            assert_eq!(
                report
                    .tests
                    .iter()
                    .map(|case| case.name.as_str())
                    .collect::<Vec<_>>(),
                names
            );
            if names.contains(&"keyboard") {
                assert_eq!(report.tests.last().unwrap().status, "passed");
                f.retired();
            }
        }
    }
    #[test]
    fn deferred_sibling_errors_and_explicit_preflight() {
        let f = Fixture::new(true);
        fs::write(
            f.root.join("friend.scm"),
            r#"(yinz-declare-pane) (define (render r c) "Steel companion")"#,
        )
        .unwrap();
        fs::write(
            f.root.join("smoke.integration.test.scm"),
            r#"
(test "companion" (lambda ()
  (test-session "start")
  (test-session "load" (hash "path" "./friend.scm"))
  (test-wait-for-text "Steel companion")))
(test "manifest" (lambda ()
  (test-session "start")
  (test-session "load" (hash "path" "./plugin.kdl"))))
"#,
        )
        .unwrap();
        let report = f.cli(&["--file", "demo/smoke.integration.test.scm"], "", false);
        assert_eq!(report.tests.len(), 2);
        assert_eq!(report.tests[0].status, "passed", "{report:?}");
        assert!(
            report.tests[1]
                .error
                .as_ref()
                .unwrap()
                .contains("unknown plugin runner"),
            "{report:?}"
        );
        for (config, cause) in [
            ("", "unknown plugin runner"),
            (
                "plugin_runners { local \"\" \"secret\"; }",
                "cannot load plugin_runners",
            ),
        ] {
            let report = f.cli(
                &["--file", "demo/plugin.kdl", "--filter", "companion"],
                config,
                false,
            );
            assert_eq!(report.tests.len(), 1);
            let case = &report.tests[0];
            assert!(case.error.as_ref().unwrap().contains(cause), "{report:?}");
            assert!(!case.error.as_ref().unwrap().contains("secret"));
            assert!(case.output.is_empty());
        }
        let unit = f.cli(&["demo", "--kind", "unit"], &f.config(), false);
        assert!(unit.tests[0].error.as_ref().unwrap().contains("Steel-only"));
        fs::write(f.root.join("plugin.kdl"), "x".repeat(65537)).unwrap();
        let oversized = f.cli(&["demo"], &f.config(), false);
        assert!(oversized.tests.iter().all(|case| case.output.is_empty()
            && case
                .error
                .as_ref()
                .is_some_and(|error| error.contains("exceeds") && error.len() < 4096)));
        fs::write(f.root.join("plugin.kdl"), "invalid").unwrap();
        let report = f.cli(&["demo"], &f.config(), false);
        assert!(report
            .tests
            .iter()
            .all(|case| case.output.is_empty()
                && case.error.as_ref().unwrap().contains("read manifest")));
        assert!(!f.root.join("calls").exists());
    }

    fn api(f: &Fixture, grants: &str, kind: &str, expected: &str) {
        // The live host caches grants by plugin URL across sessions.
        let caller = tempfile::tempdir().unwrap();
        let path = caller.path().canonicalize().unwrap().join("caller.scm");
        let ready = (expected == "running request").then(|| {
            let socket = std::os::unix::net::UnixDatagram::bind(f.root.join("notify")).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(20)))
                .unwrap();
            socket
        });
        fs::write(
            &path,
            r#"
(yinz-declare-pane)
(define state "waiting")
(define pending #f)
(define (show text) (set! state text) (yinz-request-render))
(define (load config)
  (yinz-then (yinz-wait-for-permissions '(GRANTS)) (lambda (_)
    (yinz-command (hash "Subscribe" '("Key")))
    (show "ready for request"))))
(define (update event)
  (when (and (hash? event) (hash-contains? event "Key"))
    (if pending (yinz-cancel! pending)
      (begin
        (show "running request")
        (define failure (with-handler %async-error
          (set! pending (yinz-test-plugin "demo" (hash "kind" "KIND")))
          (yinz-catch (yinz-then pending (lambda (report)
            (define tests (hash-ref report "tests"))
            (unless (= 1 (length tests)) (error "expected one case"))
            (define result (car tests))
            (if (equal? (hash-ref result "status") "passed")
              (show (string-append "passed " (hash-ref result "name")))
              (show (hash-ref result "error")))))
            (lambda (e) (show (string-append "rejected " e)))) #f))
        (when failure (show failure)))))
  #t)
(define (render rows columns) state)
"#
            .replace("GRANTS", grants)
            .replace("KIND", kind),
        )
        .unwrap();
        let mut session = TestRunner::new(TERMINAL_SIZE)
            .with_config(&format!(
                "load_plugins clear-defaults=true {{}}\n{}",
                f.config()
            ))
            .with_layout(LayoutInfo::Stringified(format!(
                "layout {{ pane {{ plugin location=\"file:{}\"; }}; }}",
                path.display()
            )))
            .start();
        session.wait_until("caller permission prompt", |s| {
            s.contains("Plugin permissions")
        });
        session.send_stdin(b"\t\r");
        session.wait_until("caller loaded", |s| s.contains("ready for request"));
        session.send_stdin(b"r");
        session.wait_until(expected, |s| s.contains(expected));
        if let Some(ready) = ready {
            let mut message = [0; 3];
            ready.recv(&mut message).unwrap_or_else(|error| {
                panic!("peer never received key: {error} {:?}", session.snapshot())
            });
            assert_eq!(&message, b"key");
            let [leader, child, group] = f.group();
            let live = f.live();
            assert!(live.contains(&(leader, group)) && live.contains(&(child, group)));
            session.send_stdin(b"c");
            session.wait_until("cancelled promise", |s| s.contains("cancel"));
            f.retired();
        } else if expected == "passed keyboard" {
            f.retired();
        } else {
            assert!(!f.root.join("calls").exists());
        }
        session.quit();
    }

    const AUTHORIZED: &str = r#""AuthorPlugins" "RunActionsAsUser" "ReadApplicationState""#;

    #[test]
    fn api_configured_and_active_cancel() {
        let f = Fixture::new(true);
        api(&f, AUTHORIZED, "all", "passed keyboard");
        let f = Fixture::new(true);
        f.suite("", r#"(test-wait-for-text "keep waiting" 25000)"#);
        api(&f, AUTHORIZED, "integration", "running request");
    }

    #[test]
    fn api_rejects_before_initialization() {
        let f = Fixture::new(true);
        api(&f, AUTHORIZED, "unit", "Steel-only");
        api(&f, r#""RunActionsAsUser""#, "integration", "AuthorPlugins");
        api(&f, r#""AuthorPlugins""#, "integration", "RunActionsAsUser");
        api(
            &f,
            r#""AuthorPlugins" "RunActionsAsUser""#,
            "integration",
            "manifest grants exceed",
        );
        f.suite(r#""RunCommands""#, "#t");
        api(&f, AUTHORIZED, "integration", "test grants exceed");
        f.suite("", "#t");
        fs::write(
            f.root.join("plugin.kdl"),
            CUSTOM.replace("local", "missing"),
        )
        .unwrap();
        api(&f, AUTHORIZED, "integration", "unknown plugin runner");
    }
}

#[test]
fn installed_external_agent_provider() {
    let data = installed_builtins();
    let report = yinz_server::plugin_testing::run(
        data.path(),
        &yinz_steel_builtins::fixture_dir().join("external-agent.integration.test.scm"),
        &PluginTestOptions {
            kind: PluginTestKind::Integration,
            ..Default::default()
        },
        None,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
    assert_eq!(report.tests.len(), 1);
}

#[cfg(unix)]
mod external_sessions {
    use nix::{errno::Errno, sys::signal::killpg, unistd::Pid};
    use serde_json::Value;
    use std::process::{Command, Stdio};
    use std::{fs, path::Path, time::Instant};
    struct Session(tempfile::TempDir);
    impl Session {
        fn command(&self) -> Command {
            let mut cmd = Command::new(std::env::var_os("YINZ_COMPILATION_WORKER").unwrap());
            let dir = self.0.path();
            cmd.arg("--data-dir")
                .arg(dir.join("data"))
                .arg("--config")
                .arg(dir.join("config.kdl"))
                .env("SHELL", "/bin/sh")
                .env("PS1", "SHELL READY> ")
                .stdin(Stdio::null());
            for key in [
                "HOME",
                "TMPDIR",
                "YINZ_SOCKET_DIR",
                "XDG_CACHE_HOME",
                "XDG_CONFIG_HOME",
                "XDG_DATA_HOME",
            ] {
                cmd.env(key, dir);
            }
            for key in ["YINZ", "YINZ_SESSION_NAME", "YINZ_PANE_ID", "YINZ_PANE_REF"] {
                cmd.env_remove(key);
            }
            cmd
        }
        fn run(&self, args: &[&str]) -> String {
            let mut child = self
                .command()
                .args(args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
            while child.try_wait().unwrap().is_none() {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    panic!("{args:?} timeout {:?}", child.wait_with_output());
                }
                std::thread::yield_now();
            }
            let result = child.wait_with_output().unwrap();
            assert!(result.status.success(), "{result:?}");
            String::from_utf8(result.stdout).unwrap()
        }
    }
    impl Drop for Session {
        fn drop(&mut self) {
            let result = self.command().args(["kill-session", "rpc"]).output();
            if !matches!(&result, Ok(output) if output.status.success()) {
                if std::thread::panicking() {
                    eprintln!("kill-session failed: {result:?}");
                } else {
                    panic!("kill-session failed: {result:?}");
                }
            }
        }
    }
    impl Session {
        fn start(&self) {
            let dir = self.0.path();
            std::fs::write(
                dir.join("layout.kdl"),
                "layout { pane command=\"/bin/sh\"; }\n",
            )
            .unwrap();
            self.run(&[
                "--layout",
                dir.join("layout.kdl").to_str().unwrap(),
                "attach",
                "--create-background",
                "rpc",
            ]);
        }
        fn plugins(&self, op: &str, target: &str) -> Value {
            let result = self.run(&["--session", "rpc", "plugins", op, target, "--json"]);
            serde_json::from_str(&result).unwrap()
        }
        fn wait(&self, id: &Value, state: &str) {
            let deadline = Instant::now() + yinz_integration_tests::default_timeout();
            loop {
                let list = self.plugins("list", "--running");
                let status = list["plugins"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|p| p["id"] == *id)
                    .unwrap();
                if status["state"] == state {
                    return;
                }
                assert!(Instant::now() < deadline, "{status}");
            }
        }
    }

    fn processes(site: &Path) -> (Pid, Pid) {
        let log = fs::read_to_string(site.join("calls")).unwrap();
        let (runner, server) = log
            .lines()
            .find_map(|line| line.strip_prefix("process "))
            .unwrap()
            .split_once(' ')
            .unwrap();
        let runner = Pid::from_raw(runner.parse().unwrap());
        let server = Pid::from_raw(server.parse().unwrap());
        assert!(runner.as_raw() > 1 && server.as_raw() > 1);
        assert_eq!(killpg(runner, None), Ok(()));
        assert_eq!(nix::sys::signal::kill(server, None), Ok(()));
        (runner, server)
    }

    fn retired_group(pid: Pid) {
        let deadline = Instant::now() + yinz_integration_tests::default_timeout();
        while killpg(pid, None) != Err(Errno::ESRCH) {
            assert!(Instant::now() < deadline, "still running: {pid}");
            std::thread::yield_now();
        }
    }

    fn retired_workers(dir: &Path) {
        let mut names = Vec::new();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if !path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("worker-")
            {
                continue;
            }
            let log = fs::read_to_string(path).unwrap();
            let (name, pid) = log
                .lines()
                .next()
                .unwrap()
                .strip_prefix("worker ")
                .unwrap()
                .split_once(' ')
                .unwrap();
            names.push(name.to_owned());
            let pid = Pid::from_raw(pid.parse().unwrap());
            assert!(pid.as_raw() > 1);
            retired_group(pid);
        }
        names.sort();
        assert_eq!(names, ["first", "first", "second", "second"]);
    }

    #[test]
    fn external_fixture_real_session_worker_reload_crash_and_timeout() {
        let session = Session(tempfile::tempdir().unwrap());
        let dir = session.0.path();
        fs::write(
            dir.join("config.kdl"),
            "load_plugins clear-defaults=true {}\ndetachable_panes false\n",
        )
        .unwrap();
        session.start();
        let site = dir.join("literal %2C #雪");
        fs::create_dir(&site).unwrap();
        let binary = std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap();
        yinz_test_support::copy_executable(Path::new(&binary), &site.join("peer"));
        let manifest = site.join("plugin.kdl");
        let url = url::Url::from_file_path(&manifest).unwrap();
        let write = |mode: &str, workers: &str| {
            fs::write(
                &manifest,
                format!(
                    "runner \"exec\"\ncommand \"./peer\" \"manifest-{mode}\" \"demo\"\n{workers}\n"
                ),
            )
            .unwrap();
        };
        let roster = r#"workers "first" "second""#;
        fs::write(site.join("names.json"), r#"["first","second"]"#).unwrap();
        write("names-workers", roster);
        let started = session.plugins("start", url.as_str());
        let id = &started["plugins"][0]["id"];
        let target = format!("plugin_{}", id.as_u64().unwrap());
        session.wait(id, "running");
        assert!(fs::read_to_string(site.join("calls"))
            .unwrap()
            .lines()
            .any(|line| line == "names"));
        write("workers-load-crash", roster);
        assert_eq!(session.plugins("reload", &target)["plugins"][0]["id"], *id);
        session.wait(id, "failed");
        retired_workers(&site);
        write("providers", "");
        session.plugins("reload", &target);
        session.wait(id, "running");
        let log = fs::read_to_string(site.join("calls")).unwrap();
        assert!(
            log.contains("project denied:") && log.contains("requires 'RunCommands'"),
            "{log}"
        );
        write("hang", "");
        session.plugins("reload", &target);
        session.wait(id, "running");
        let (runner, _) = processes(&site);
        assert_eq!(
            session.plugins("stop", &target)["plugins"][0]["state"],
            "stopped"
        );
        assert!(fs::read_to_string(site.join("calls"))
            .unwrap()
            .lines()
            .any(|line| line == format!("hanging unload {runner}")));
        retired_group(runner);
    }

    #[test]
    fn external_fixture_real_session_palette() {
        use std::{io::Write, sync::Mutex};
        use yinz_integration_tests::{client_screen::ClientScreen, TERMINAL_SIZE};
        use yinz_ipc::{
            consts::ipc_connect,
            ipc::{ClientToServerMsg as Client, IpcSenderWithContext, ServerToClientMsg as Server},
        };
        use yinz_types::input::cli_assets::CliAssets;

        let session = Session(tempfile::tempdir().unwrap());
        let dir = session.0.path();
        fs::write(dir.join("config.kdl"), super::table_config(dir)).unwrap();
        session.start();
        let socket = dir
            .join(yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR.as_str())
            .join("rpc");
        let mut sender = IpcSenderWithContext::<Client>::new(ipc_connect(&socket).unwrap());
        let mut receiver = sender.get_receiver::<Server>().unwrap();
        sender
            .send_client_msg(Client::AttachClient {
                cli_assets: CliAssets {
                    terminal_window_size: TERMINAL_SIZE,
                    config_file_path: Some(dir.join("config.kdl")),
                    ..Default::default()
                },
                tab_number_to_focus: None,
                pane_to_focus: None,
            })
            .unwrap();
        let screen = ClientScreen::new(Mutex::new(TERMINAL_SIZE).into());
        let mut wait = |needles: &[&str]| {
            let deadline = Instant::now() + yinz_integration_tests::default_timeout();
            loop {
                let Some((message, _)) = receiver.recv_server_msg_until(deadline).msg() else {
                    panic!("waiting for {needles:?}: {:?}", screen.snapshot().lines());
                };
                if let Server::Render { content } = message {
                    screen.writer().write_all(content.as_bytes()).unwrap();
                    let grid = screen.snapshot();
                    if needles.iter().all(|text| grid.contains(text)) {
                        return;
                    }
                }
            }
        };
        let mut key = |name: &str, bytes: &[u8]| {
            sender
                .send_client_msg(Client::Key {
                    key: name.parse().unwrap(),
                    raw_bytes: bytes.to_vec(),
                    is_kitty_keyboard_protocol: false,
                })
                .unwrap();
        };
        // Attachment is queued separately from key routing.
        wait(&["SHELL READY>"]);
        key("Ctrl Alt p", b"\x1b\x10");
        wait(&["Do · Project:"]);
        for ch in "tableex".chars() {
            key(&ch.to_string(), &[ch as u8]);
        }
        wait(&["tableex", "Open table example"]);
        key("Enter", b"\r");
        wait(&["Jump to number"]);
        key("Enter", b"\r");
        wait(&["Opened the original table action."]);
    }

    #[test]
    fn external_fixture_real_session_keyboard_and_assertion_cleanup() {
        let session = Session(tempfile::tempdir().unwrap());
        let dir = session.0.path();
        let site = dir.join("keyboard");
        fs::create_dir(&site).unwrap();
        let binary = std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap();
        yinz_test_support::copy_executable(Path::new(&binary), &site.join("peer"));
        fs::write(
            site.join("plugin.kdl"),
            "runner \"exec\"\ncommand \"./peer\" \"manifest-keyboard\" \"demo\"\npane\n",
        )
        .unwrap();
        fs::write(
            dir.join("config.kdl"),
            "load_plugins clear-defaults=true {}\ndetachable_panes false\n",
        )
        .unwrap();
        fs::write(
            dir.join("layout.kdl"),
            format!(
                "layout {{ pane {{ plugin location=\"file:{}\"; }}; }}",
                site.display()
            ),
        )
        .unwrap();
        let wait = |needle: &str| {
            let deadline = Instant::now() + yinz_integration_tests::default_timeout();
            loop {
                let log = fs::read_to_string(site.join("calls")).unwrap_or_default();
                if log.contains(needle) {
                    break log;
                }
                assert!(Instant::now() < deadline, "{needle}: {log}");
                std::thread::yield_now();
            }
        };
        let mut client = session
            .command()
            .arg("--layout")
            .arg(dir.join("layout.kdl"))
            .args([
                "terminal",
                "rpc",
                "--create",
                "--headless",
                "--duration-secs",
                "60",
            ])
            .spawn()
            .unwrap();
        wait("render");
        session.run(&["--session", "rpc", "action", "send-keys", "x"]);
        let log = wait("\"Char\":\"x\"");
        let (runner, server) = processes(&site);
        let failure = std::panic::catch_unwind(move || {
            let _session = session;
            assert!(log.contains("missing key"), "controlled keyboard assertion");
        })
        .unwrap_err();
        assert_eq!(
            failure.downcast_ref::<&str>(),
            Some(&"controlled keyboard assertion")
        );
        retired_group(runner);
        client.wait().unwrap();
        let deadline = Instant::now() + yinz_integration_tests::default_timeout();
        while nix::sys::signal::kill(server, None) != Err(Errno::ESRCH) {
            assert!(
                Instant::now() < deadline,
                "server {server} survived failure"
            );
            std::thread::yield_now();
        }
    }

    #[test]
    fn external_fixture_real_session_provider_events() {
        let session = Session(tempfile::tempdir().unwrap());
        let dir = session.0.path();
        let stage =
            |kind| yinz_test_support::stage_sdk_peer(dir, kind, r#"permissions "RunCommands""#);
        let observer = stage("fixture-agent");
        let secondary = stage("secondary-agent");
        fs::write(
            dir.join("config.kdl"),
            format!(
                r#"plugins {{
    observer location="file:{}" {{ shared true; }}
    secondary location="file:{}" {{ shared true; }}
}}
load_plugins clear-defaults=true {{ "observer"; }}
detachable_panes false
"#,
                observer.display(),
                secondary.display()
            ),
        )
        .unwrap();
        session.start();
        let wait = |marker: &str| {
            let deadline = Instant::now() + yinz_integration_tests::default_timeout();
            while !observer.join(marker).exists() {
                assert!(
                    Instant::now() < deadline,
                    "missing {marker}: {}",
                    session.plugins("list", "--running")
                );
                std::thread::yield_now();
            }
        };
        wait("ready");
        let started = session.plugins("start", "secondary");
        let id = started["plugins"][0]["id"].as_u64().unwrap();
        wait("added");
        session.plugins("stop", &format!("plugin_{id}"));
        wait("removed");
    }

    #[test]
    fn external_fixture_real_session_rpc() {
        let session = Session(tempfile::tempdir().unwrap());
        let dir = session.0.path();
        let caller = yinz_test_support::stage_sdk_peer(
            dir,
            "caller",
            r#"permissions "ReadCliPipes" "MessageAndLaunchOtherPlugins""#,
        );
        let service = yinz_test_support::stage_sdk_peer(
            dir,
            "service",
            r#"permissions "PluginData" "MessageAndLaunchOtherPlugins""#,
        );
        std::fs::write(
            dir.join("config.kdl"),
            format!(
                r#"plugins {{
        caller location="file:{}" {{ shared true; }}
        service location="file:{}" {{ shared true; }}
    }}
    load_plugins clear-defaults=true {{ "service"; "caller"; }}
    detachable_panes false
"#,
                caller.display(),
                service.display()
            ),
        )
        .unwrap();
        session.start();
        let echo = |payload: &str| -> serde_json::Value {
            let response = session.run(&[
                "--session",
                "rpc",
                "action",
                "pipe",
                "--plugin",
                "caller",
                "--name",
                "echo",
                "--",
                payload,
            ]);
            serde_json::from_str(&response).unwrap_or_else(|e| panic!("{e}: {response}"))
        };
        let result = echo("hello");
        assert!(result["caller"].is_number(), "{result}");
        let reply = &result["reply"]["Ok"];
        assert_eq!(reply["source"], result["caller"]);
        assert_eq!(reply["echo"], "hello");
        assert_eq!(reply["rows"], serde_json::json!([[{"Text":"hello"}]]));
        let service = &result["service"];
        assert_ne!(service, &result["caller"]);
        let target = format!("plugin_{}", service.as_u64().unwrap());
        session.plugins("reload", &target);
        session.wait(service, "running");
        assert_eq!(echo("read")["reply"]["Ok"]["rows"], reply["rows"]);
        assert_eq!(echo("fail")["reply"]["Err"], "fixture RPC failure");
        assert_eq!(echo("large")["reply"]["Err"], "reply exceeds 32 KiB");
    }
}

#[test]
fn external_fixture_forms_markdown_and_keyboard() {
    use yinz_integration_tests::{LayoutInfo, TestRunner, TERMINAL_SIZE};
    let root = tempfile::tempdir().unwrap();
    let plugin = yinz_integration_tests::test_env::stage_example(root.path(), "forms");
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified(format!(
            "layout {{ pane {{ plugin location=\"file:{}\"; }}; }}",
            plugin.display()
        )))
        .start();
    session.wait_until("Markdown field label", |grid| grid.contains("Name"));
    session.send_stdin(b"Z");
    session.send_stdin(b"\x1b[200~oe\x1b[201~");
    session.wait_until("form input", |grid| grid.contains("Zoe"));
    session.quit();
}
