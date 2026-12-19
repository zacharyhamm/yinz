use super::panes_tests::Harness;
use serde_json::{json, Value};

#[test]
fn agent_exit_hook_events_keep_string_payloads_and_use_normal_subscriptions() {
    let mut h = Harness::new(
        r#"
        (define received '())
        (define stop (yinz-on-event "Hook"
          (lambda (event) (set! received (append received (list event))) #f)))
        "#,
    );
    assert_eq!(h.sent("Subscribe"), vec![json!(["Hook"])]);
    let firing = json!({"point":"agent_exit", "payload":{
        "agent_pane_id":"7", "agent_pane_title":"Review", "agent_exit_code":"17",
        "agent_cwd":"/work", "agent_command":"claude --resume sid", "agent_kind":"claude",
        "agent_target":"local", "agent_session_id":"sid"
    }});
    h.event(json!({"Hook":firing}));
    h.event(json!({"Hook":firing}));
    assert_eq!(h.value("received"), json!([firing, firing]));
    h.eval("(stop)");
    h.event(json!({"Hook":firing}));
    assert_eq!(h.value("received"), json!([firing, firing]));
}

fn manifest(h: &mut Harness, panes: Value) {
    h.event(json!({"PaneUpdate":{"panes":{"0":panes}}}));
}
fn pane(id: u32, state: &str) -> Value {
    json!({"id":id,"is_plugin":false,"agent":{"kind":"codex","state":state,"session_id":"session"}})
}
fn hook(h: &mut Harness, id: u32, kind: &str) {
    h.event(json!({"AgentEvent":{"pane_id":id,"hook":kind,"state":"Idle","last_message":"done","session_id":"session"}}));
}

#[test]
fn agent_cache_state_turn_fallback_and_cancellation_preserve_client() {
    let mut h = Harness::new("(define results '())");
    h.eval(r#"
      (define missing (yinz-agent-info 7))
      (define waits (list (yinz-agent-wait-for-state 7 "idle" (hash "after" '("busy" "Waiting")))
        (yinz-agent-wait-for-event (hash "Terminal" 7) '("PreToolUse"))
        (yinz-agent-wait-for-turn 7) (yinz-agent-wait-for-turn 8 (hash "fallback" "idle"))
        (yinz-agent-wait-for-turn 9 (hash "fallback" "idle")) (yinz-agent-wait-for-turn 10 (hash "fallback" "idle"))))
      (for-each (lambda (i)
        (yinz-catch (yinz-then (list-ref waits i) (lambda (r) (yinz-command "GetPluginIds") (set! results (cons (list i r) results))))
          (lambda (e) (set! results (cons (list i e) results))))) (range 0 6))
      (yinz-cancel! (list-ref waits 4))
    "#);
    assert!(h.value("missing").is_null());
    manifest(&mut h, json!([pane(7, "Idle"), pane(8, "Idle")]));
    h.eval("(define saved (yinz-agent-all))");
    hook(&mut h, 7, "SessionStart");
    hook(&mut h, 8, "Stop");
    hook(&mut h, 99, "Stop");
    manifest(
        &mut h,
        json!([pane(7, "Busy"), pane(8, "Waiting"), pane(10, "Waiting")]),
    );
    manifest(
        &mut h,
        json!([pane(7, "Idle"), pane(8, "Idle"), pane(10, "Idle")]),
    );
    hook(&mut h, 7, "PreToolUse");
    hook(&mut h, 7, "StopFailure");
    hook(&mut h, 7, "Interrupt");
    manifest(&mut h, json!([]));
    h.eval("(define missing-after (yinz-agent-info 7)) (define empty (yinz-agent-all))");
    assert!(h.value("missing-after").is_null());
    assert_eq!(h.value("empty"), json!({}));
    assert_eq!(h.value("saved")["8"]["state"], "Idle");
    let results = h.value("results");
    let rows = results.as_array().unwrap();
    assert_eq!(rows.len(), 6);
    let get = |id| rows.iter().find(|r| r[0] == id).unwrap()[1].clone();
    assert_eq!(get(0)["agent"]["state"], "Idle");
    assert_eq!(get(1)["hook"], "PreToolUse");
    assert_eq!(
        get(2),
        json!({"hook":"StopFailure","message":"done","state":"Idle","sessionId":"session"})
    );
    assert_eq!(get(3)["hook"], "Stop");
    assert_eq!(get(4), "operation cancelled");
    assert!(get(5)["hook"].is_null());
    assert!(h
        .commands
        .lock()
        .unwrap()
        .iter()
        .filter(|(c, _)| c == "GetPluginIds")
        .all(|(_, client)| client == 2));
}

#[test]
fn agent_prompt_validation_bracketed_paste_order_and_unbounded_waits() {
    let mut h = Harness::new("(define errors '()) (define completed #f)");
    h.eval(r#"
      (for-each (lambda (pane) (yinz-catch (yinz-agent-wait-for-turn pane) (lambda (e) (set! errors (cons e errors)))))
        (list -1 1.5 4294967296 (hash "Plugin" 7) (hash "Terminal" 7 "Plugin" 8) "7" json-null))
      (for-each (lambda (op) (yinz-catch op (lambda (e) (set! errors (cons e errors)))))
        (list (yinz-agent-wait-for-state 7 "broken") (yinz-agent-wait-for-event 7 '(1))
          (yinz-agent-prompt 7 42 (hash "fallback" "idle"))
          (yinz-agent-prompt 7 "go" (hash "enter" "yes" "fallback" "idle"))))
    "#);
    assert_eq!(h.value("errors").as_array().unwrap().len(), 11);
    assert!(h.commands.lock().unwrap().is_empty());
    h.eval(r#"
      (yinz-agent-send 7 "draft" (hash "enter" #f)) (yinz-agent-send 7 "submit")
      (yinz-then (yinz-agent-prompt 7 "prompt") (lambda (reply) (set! completed (hash-ref reply "message"))))
      (define pending (yinz-agent-prompt 8 "cancel" (hash "enter" #f)))
      (yinz-catch pending (lambda (e) (set! errors (cons e errors)))) (yinz-cancel! pending)
    "#);
    h.advance(60000);
    assert_eq!(h.value("completed"), false);
    hook(&mut h, 8, "Stop");
    hook(&mut h, 7, "Stop");
    assert_eq!(h.value("completed"), "done");
    let writes = h.sent("WriteToPaneId");
    let text: Vec<String> = writes
        .iter()
        .map(|w| String::from_utf8(crate::binary::decode(&w[0]).unwrap()).unwrap())
        .collect();
    assert_eq!(
        text,
        [
            "\x1b[200~draft\x1b[201~",
            "\x1b[200~submit\x1b[201~",
            "\r",
            "\x1b[200~prompt\x1b[201~",
            "\r",
            "\x1b[200~cancel\x1b[201~"
        ]
    );
    assert!(h
        .commands
        .lock()
        .unwrap()
        .iter()
        .all(|(c, _)| c.get("Subscribe").is_some() || c.get("WriteToPaneId").is_some()));
}

#[test]
fn agent_control_correlates_responses_without_raw_input_and_spawn_keeps_spec() {
    let mut h = Harness::new("(define responses '())");
    h.eval(r#"
      (yinz-agent-register-provider (hash "kind" "fixture-agent" "executable" "fixture-agent" "input" (hash "submit_key" "Ctrl j")))
      (define providers (yinz-agent-providers))
      (for-each (lambda (wait)
        (yinz-then (yinz-agent-control (hash "Prompt" (hash "pane_id" (hash "Terminal" 7) "prompt" "work" "wait" wait "timeout_ms" 30000)))
          (lambda (value) (set! responses (cons value responses))))) '(#f #t))
      (define spawned (yinz-agent-spawn (hash "kind" "codex")))
      (yinz-agent-spawn-details (hash "kind" "claude" "permission_mode" "plan" "worktree_dir" ".trees"
        "sourceDirectory" "/host/project" "startSuppressed" #t "context" (hash "key" "value")))
    "#);
    assert_eq!(h.value("providers")[0]["kind"], "fixture-agent");
    assert_eq!(h.value("spawned"), json!({"Terminal":7}));
    assert!(h.sent("WriteToPaneId").is_empty());
    h.event(json!({"CustomMessage":["agent-response","{\"id\":\"stale\",\"response\":{}}"]}));
    assert_eq!(h.value("responses"), json!([]));
    for request in h.sent("AgentControl") {
        h.event(json!({"CustomMessage":["agent-response",json!({"id":request["id"],"response":{"outcome":"completed","message":"done","agents":[]}}).to_string()]}));
    }
    assert_eq!(h.value("responses").as_array().unwrap().len(), 2);
    let spawned = h.sent("SpawnAgent");
    assert_eq!(spawned[0]["spec"], json!({"kind":"codex"}));
    assert!(spawned[0]["source_directory"].is_null());
    assert_eq!(spawned[0]["start_suppressed"], false);
    assert_eq!(spawned[1]["spec"]["permission_mode"], "plan");
    assert_eq!(spawned[1]["source_directory"], "/host/project");
    assert_eq!(spawned[1]["context"], json!({"key":"value"}));
}

#[test]
fn agent_observers_release_on_cancel_and_dispatch_errors() {
    for command in ["Subscribe", "WriteToPaneId"] {
        let mut h = Harness::new("(define error #f)");
        *h.failure.lock().unwrap() = Some(command.into());
        h.eval("(yinz-catch (yinz-agent-prompt 7 \"fail\" (hash \"fallback\" \"idle\")) (lambda (message) (set! error message)))");
        assert_eq!(h.value("error"), format!("{command} dispatch failed"));
        *h.failure.lock().unwrap() = None;
        h.eval("(yinz-command (hash \"Unsubscribe\" '(\"AgentEvent\" \"PaneUpdate\")))");
        assert_eq!(
            h.sent("Unsubscribe").last().unwrap(),
            &json!(["AgentEvent", "PaneUpdate"])
        );
    }
    let mut h = Harness::new("(define calls 0)");
    h.eval("(define off (yinz-agent-on (lambda (_) (set! calls (+ calls 1))))) (off) (off)");
    hook(&mut h, 7, "Stop");
    assert_eq!(h.value("calls"), 0);
}

#[test]
fn agent_send_keeps_large_prompt_bytes_compact_and_exact() {
    let mut h = Harness::new("");
    h.eval("(yinz-agent-send 7 (make-string 200000 #\\x) (hash \"enter\" #f))");
    let writes = h.sent("WriteToPaneId");
    assert_eq!(writes.len(), 1);
    assert!(writes[0][0].is_object());
    let bytes = crate::binary::decode(&writes[0][0]).unwrap();
    assert_eq!(bytes.len(), 200012);
    assert!(bytes.starts_with(b"\x1b[200~"));
    assert!(bytes.ends_with(b"\x1b[201~"));
    assert!(bytes[6..bytes.len() - 6].iter().all(|byte| *byte == b'x'));
    assert_eq!(writes[0][1], json!({"Terminal": 7}));
}

#[test]
fn agent_restart_returns_a_deferred_and_preserves_options_and_errors() {
    let mut h = Harness::new("(define reply #f) (define failure #f)");
    h.eval(
        r#"(yinz-then (yinz-agent-restart (hash "Terminal" 7)
      (hash "prompt" "P" "session" "resume" "context" (hash "job" "fix")))
      (lambda (value) (set! reply value)))"#,
    );
    assert_eq!(
        h.value("reply"),
        json!({"pane_id":{"Terminal":7},"session_id":"sid","command":["claude","P"]})
    );
    assert_eq!(
        h.sent("RestartAgentPane"),
        vec![
            json!({"pane_id":{"Terminal":7},"prompt":"P","session":"resume","context":{"job":"fix"}})
        ]
    );
    h.eval(r#"(yinz-agent-restart 7 (hash "session" "fresh"))"#);
    assert_eq!(h.sent("RestartAgentPane")[1]["prompt"], Value::Null);
    *h.failure.lock().unwrap() = Some("RestartAgentPane".into());
    h.eval(r#"(yinz-catch (yinz-agent-restart 7 (hash "session" "resume")) (lambda (message) (set! failure message)))"#);
    assert_eq!(h.value("failure"), "RestartAgentPane dispatch failed");
    h.eval(r#"(yinz-catch (yinz-agent-restart (hash "Plugin" 7) (hash "session" "fresh")) (lambda (message) (set! failure message)))"#);
    assert!(h.value("failure").as_str().unwrap().contains("terminal ID"));
}

#[test]
fn agent_view_correlates_false_null_errors_and_releases_all_registrations() {
    let mut h = Harness::new(
        r#"
      (define results '()) (define errors '())
      (define a (yinz-agent-view (hash "op" "list")))
      (define b (yinz-agent-view (hash "op" "focus")))
      (yinz-then a (lambda (v) (set! results (cons v results))))
      (yinz-catch b (lambda (e) (set! errors (cons (yinz-agent-view-error e) errors))))
    "#,
    );
    let sent = h.sent("AgentView");
    h.event(json!({"CustomMessage":["agent-view-response","not json"]}));
    h.event(json!({"CustomMessage":["agent-view-response",json!({"id":"unrelated","reply":{}}).to_string()]}));
    h.event(json!({"CustomMessage":["agent-view-response",json!({"id":sent[1]["id"],"reply":{"error":{"code":"unavailable","message":"detached"}}}).to_string()]}));
    h.event(json!({"CustomMessage":["agent-view-response",json!({"id":sent[0]["id"],"reply":{"ok":false}}).to_string()]}));
    assert_eq!(h.value("results"), json!([false]));
    assert_eq!(h.value("errors")[0]["code"], "unavailable");
    h.eval("(define mapped (yinz-web-agent-error->status (car errors)))");
    assert_eq!(h.value("mapped"), 409);
    h.eval("(define c (yinz-agent-view (hash \"op\" \"list\"))) (yinz-then c (lambda (v) (set! results (cons v results))))");
    let id = h.sent("AgentView").last().unwrap()["id"].clone();
    h.event(json!({"CustomMessage":["agent-view-response",json!({"id":id,"reply":{"ok":null}}).to_string()]}));
    assert_eq!(h.value("results"), json!([null, false]));
    h.eval("(define timers (length (hash-keys->list %async-timers))) (define handlers (length (hash-keys->list %async-handlers))) (define operations (length (hash-keys->list %async-operations)))");
    for name in ["timers", "handlers", "operations"] {
        assert_eq!(h.value(name), 0);
    }
}
#[test]
fn agent_view_timeout_cancel_malformed_and_send_failure_have_encoded_provenance() {
    let mut h = Harness::new(
        r#"(define errors '()) (define (record op) (yinz-catch op (lambda (e) (set! errors (cons (yinz-agent-view-error e) errors)))))
      (record (yinz-agent-view (hash "op" "focus")))"#,
    );
    h.advance(40000);
    assert_eq!(h.value("errors")[0]["origin"], "timeout");
    h.eval("(define mapped (yinz-web-agent-error->status (car errors)))");
    assert_eq!(h.value("mapped"), 503);
    h.eval("(define cancel (yinz-agent-view (hash \"op\" \"list\"))) (record cancel) (yinz-cancel! cancel)");
    assert_eq!(h.value("errors")[0]["origin"], "cancel");
    h.eval("(record (yinz-agent-view (hash \"op\" \"list\")))");
    let id = h.sent("AgentView").last().unwrap()["id"].clone();
    h.event(json!({"CustomMessage":["agent-view-response",json!({"id":id,"reply":{"ok":true,"error":{}}}).to_string()]}));
    assert_eq!(h.value("errors")[0]["origin"], "sdk");
    *h.failure.lock().unwrap() = Some("AgentView".into());
    h.eval("(record (yinz-agent-view (hash \"op\" \"list\")))");
    assert_eq!(h.value("errors")[0]["code"], "failed");
    h.eval("(define pending (length (hash-keys->list %async-operations)))");
    assert_eq!(h.value("pending"), 0);
    for (code, status) in [
        ("invalid", 400),
        ("not_found", 404),
        ("target_changed", 409),
        ("destination_closed", 409),
        ("launch_rejected", 409),
        ("launch_failed", 502),
        ("paused", 503),
        ("launch_unknown", 503),
        ("unavailable", 503),
        ("failed", 502),
        ("other", 502),
    ] {
        h.eval(&format!(
            r#"(define status (yinz-web-agent-error->status (hash "code" "{code}")))"#
        ));
        assert_eq!(h.value("status"), status);
    }
}
