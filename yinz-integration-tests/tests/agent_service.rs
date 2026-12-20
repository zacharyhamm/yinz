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
(define (load config)
  (yinz-then (yinz-wait-for-permissions '("RunCommands" "ReadApplicationState" "WriteToStdin" "MessageAndLaunchOtherPlugins"))
    (lambda (_)
      (set! pane (yinz-command (hash "OpenCommandPane" (list (hash "path" "sh" "cwd" "/same" "remote_host" "alpha") (hash)))))
      (yinz-command (hash "MessageToPlugin" (hash "message_name" "agent_subscribe" "message_args" (hash) "plugin_config" (hash)))))))
(define (pipe message)
  (when (and pane (equal? (hash-ref message "name") "agent_snapshot"))
    (define rows (hash-ref (yinz-json-parse (hash-ref message "payload")) "panes"))
    (when (pair? rows)
      (define p (car rows))
      (when (and (= (hash-ref p "pane_id") (hash-ref pane "Terminal")) (equal? (hash-ref p "cwd") "/same"))
        (cond
          [(and (equal? state "starting") (equal? (hash-ref p "command") "claude"))
           (yinz-run-in-pane (hash-ref pane "Terminal") (hash "path" "sh" "cwd" "/same" "remote_host" "NEXT" "stdin" "replaced"))
           (set! state "queued replacement")]
          [(and (equal? state "queued replacement") (equal? (hash-ref p "command") "sh")
                (equal? (hash-ref p "host") "NEXT") (json-null? (hash-ref p "detected"))
                (equal? (hash-ref p "status") "Running"))
           (define info (yinz-command (hash "GetPaneInfo" pane)))
           (when (hash-contains? info "process_serial") (set! state "fresh checkout"))]))))
  #t)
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
    yinz.quit();
}
