#![cfg(unix)]
use yinz_integration_tests::{LayoutInfo, TestRunner, TERMINAL_SIZE};

#[test]
fn queued_rerun_on_the_same_host() {
    queued_rerun("alpha");
}

#[test]
fn queued_rerun_on_another_host() {
    queued_rerun("beta");
}

fn queued_rerun(next: &str) {
    let dir = tempfile::tempdir().unwrap();
    let plugin = dir.path().join("observe.scm");
    std::fs::write(&plugin,r#"
(yinz-declare-pane)
(define state "starting")
(define pane #f)
(define agent-seen #f)
(define counted #f)
(define cleared #f)
(define fresh-cwd #f)
(define fresh-command #f)
(define (advance!)
  (cond
    [(and (equal? state "starting") agent-seen counted)
     (set! state "queued replacement")
     (yinz-run-in-pane (hash-ref pane "Terminal") (hash "path" "sh" "cwd" "/same" "remote_host" "NEXT" "stdin" "replaced"))]
    [(and (equal? state "queued replacement") fresh-cwd fresh-command cleared)
     (set! state "fresh checkout")])
  #t)
(define (update event)
  (when (and pane (hash? event) (hash-contains? event "CwdChanged"))
    (define change (hash-ref event "CwdChanged"))
    (when (and (equal? (car change) pane) (equal? (cadr change) "/same")
               (equal? state "queued replacement"))
      (set! fresh-cwd #t)))
  (advance!))
(define (load config)
  (yinz-then (yinz-wait-for-permissions '("RunCommands" "ReadApplicationState" "WriteToStdin" "MessageAndLaunchOtherPlugins"))
    (lambda (_)
      (yinz-command (hash "Subscribe" '("CwdChanged")))
      (yinz-command (hash "MessageToPlugin" (hash "message_name" "agent_counts_subscribe" "message_args" (hash) "plugin_config" (hash))))
      (set! pane (yinz-command (hash "OpenCommandPane" (list (hash "path" "sh" "cwd" "/same" "remote_host" "alpha") (hash)))))
      (yinz-command (hash "MessageToPlugin" (hash "message_name" "agent_subscribe" "message_args" (hash) "plugin_config" (hash)))))))
(define (pipe message)
  (define name (hash-ref message "name"))
  (when (equal? name "agent_counts")
    (define total (hash-ref (yinz-json-parse (hash-ref message "payload")) "total"))
    (cond
      [(and (= total 1) (not cleared) (not fresh-command)) (set! counted #t)]
      [(= total 0) (when counted (set! cleared #t))]
      [else (set! state "unexpected agent count")]))
  (when (and pane (equal? name "agent_snapshot"))
    (define rows (hash-ref (yinz-json-parse (hash-ref message "payload")) "panes"))
    (when (pair? rows)
      (define p (car rows))
      (when (= (hash-ref p "pane_id") (hash-ref pane "Terminal"))
        (cond
          [(and (equal? state "starting") (equal? (hash-ref p "command") "claude")
                (equal? (hash-ref p "cwd") "/same") (equal? (hash-ref p "host") "alpha"))
           (set! agent-seen #t)]
          [(and (or cleared fresh-command (and (equal? "NEXT" "beta") (equal? (hash-ref p "host") "beta")))
                (or (equal? (hash-ref p "command") "claude") (not (json-null? (hash-ref p "detected")))))
           (set! state "stale agent")]
          [(and (equal? state "queued replacement") (equal? (hash-ref p "command") "sh")
                (equal? (hash-ref p "host") "NEXT") (json-null? (hash-ref p "detected"))
                (equal? (hash-ref p "cwd") "/same") (equal? (hash-ref p "status") "Running"))
           (define info (yinz-command (hash "GetPaneInfo" pane)))
           (when (hash-contains? info "process_serial") (set! fresh-command #t))]))))
  (advance!))
(define (render rows columns) state)
"#.replace("NEXT",next)).unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(dir.path().to_owned())
        .with_config("load_plugins clear-defaults=true { \"yinz:agent-service\"; }")
        .with_layout(LayoutInfo::Stringified(format!(
            "layout {{ tab {{ pane {{ plugin location=\"file:{}\"; }}; }}; }}",
            plugin.display()
        )))
        .start();
    yinz.wait_until("observer permissions", |grid| {
        grid.contains("Plugin permissions")
    });
    yinz.send_stdin(b"\t\r");
    let pane = yinz.expect_pty_spawn();
    pane.run_foreground(&["claude"]);
    yinz.wait_until(
        "the service saw the foreground agent and the observer queued the replacement",
        |grid| grid.contains("queued replacement"),
    );
    pane.exit(Some(0));
    pane.wait_for_stdin("replacement started", |bytes| bytes.ends_with(b"replaced"));
    yinz.wait_until(
        "the replacement has the same checkout and no old agent",
        |grid| grid.contains("fresh checkout"),
    );
    assert_eq!(pane.run_command().target.display().as_deref(), Some(next));
    let marker = format!("test plugin request {} ", yinz.session_name());
    yinz.quit();

    // Initial discovery can probe /same before the remote host is known.
    // From the queue request through shutdown neither remote rerun needs jobs or notices.
    let log = std::fs::read_to_string(yinz_integration_tests::test_env::log_file_path()).unwrap();
    let requests: Vec<_> = log
        .lines()
        .filter_map(|line| line.split_once(&marker).map(|(_, kind)| kind.trim()))
        .skip_while(|kind| *kind != "RunCommandInPane")
        .collect();
    assert!(
        requests.contains(&"MessageToPlugin"),
        "missing rerun trace: {requests:?}"
    );
    for kind in ["RunCommand", "WebRequest", "Notify"] {
        assert_eq!(requests.iter().filter(|&&k| k == kind).count(), 0, "{kind}");
    }
}
