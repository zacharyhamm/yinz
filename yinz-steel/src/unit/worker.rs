use super::protocol::{self, Operation, Request};
use super::{LifecycleResult, WorkerRuntime};
use std::io::Cursor;

#[test]
fn protocol_roundtrips_and_rejects_oversized_or_truncated_frames() {
    protocol::tests::assert_legacy_wire();
    let request = Request::Call(Operation::Eval {
        source: "(+ 1 2)".into(),
        path: None,
        root: None,
    });
    let encoded = protocol::STEEL_CODEC.encode_json(&request).unwrap();
    let decoded: Request = protocol::STEEL_CODEC
        .read_json(&mut Cursor::new(&encoded))
        .unwrap();
    assert!(
        matches!(decoded, Request::Call(Operation::Eval { source, .. }) if source == "(+ 1 2)")
    );
    assert!(protocol::STEEL_CODEC
        .read_json::<Request>(&mut Cursor::new(&encoded[..encoded.len() - 1]))
        .is_err());
    assert!(protocol::STEEL_CODEC
        .read_json::<Request>(&mut Cursor::new(u32::MAX.to_be_bytes()))
        .is_err());
}

pub(super) fn file_params(entry: std::path::PathBuf) -> super::SourceParams {
    super::SourceParams {
        location: yinz_types::input::layout::RunPluginLocation::File(entry.clone()),
        entry,
        repository_root: None,
    }
}

pub(super) fn binary() -> std::path::PathBuf {
    if let Some(binary) = std::env::var_os("YINZ_COMPILATION_WORKER") {
        return binary.into();
    }
    let target = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("target/debug");
    let example = target.join("examples/worker");
    assert!(example.is_file(), "build the isolated worker with cargo build -p yinz-steel --example worker, or use cargo x test");
    example
}

#[test]
fn history_worker_releases_transcripts_between_refreshes() {
    use serde_json::json;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let replies = Arc::new(AtomicUsize::new(0));
    let received = replies.clone();
    let run = json!({"id":"history", "pane_id":7, "kind":"claude",
        "session_id":"history", "cwd":"/work", "started_at_ms":1000,
        "ended_at_ms":null, "entries":[]});
    let headers = json!({"columns":["payload"], "rows":[[{"Text":run.to_string()}]],
        "truncated":false, "next_cursor":null});
    // A normal fetch can carry 2 MiB while the worker retains only its newest entry.
    let entries = json!({"columns":["run_id","revision","kind","text"],
        "rows":[[{"Text":"history"},{"Int":1},{"Text":"message"},{"Text":"x".repeat(1_900_000)}],
                [{"Text":"history"},{"Int":2},{"Text":"message"},{"Text":"newest"}]],
        "truncated":false,"next_cursor":null});
    let mut worker = super::WorkerRuntime::new(&binary(), move |command| {
        if let Some(fetch) = command.get("DataFetch") {
            return Ok(if fetch["request"]["entity"] == "agent_run" {
                headers.clone()
            } else {
                entries.clone()
            });
        }
        if let Some(reply) = command.get("PostMessageToPlugin") {
            let reply: serde_json::Value =
                serde_json::from_str(reply["payload"].as_str().unwrap()).unwrap();
            assert_eq!(reply["run"]["entries"][0]["text"], "newest", "{reply}");
            assert_eq!(reply["run"]["omitted_entries"], 1);
            received.fetch_add(1, Ordering::Relaxed);
            return Ok(serde_json::Value::Null);
        }
        assert!(command.get("GetLocalUtcOffset").is_some(), "{command}");
        Ok(json!(0))
    })
    .unwrap();
    worker.eval(r#"
        (define (keep-newest rows)
          (if (null? (cdr rows)) (hash-ref (car rows) "text") (keep-newest (cdr rows))))
        (define (history-worker name payload)
          (define rows (hash-ref (yinz-command (hash "DataFetch" (hash "namespace" "shared:yinz" "request" (hash "entity" "agent_run_entry")))) "rows"))
          (define entries (map (lambda (row) (hash "text" (hash-ref (list-ref row 3) "Text"))) rows))
          (yinz-post-plugin name (yinz-json-string (hash "run" (hash "entries" (list (hash "text" (keep-newest entries))) "omitted_entries" (- (length entries) 1))))))
        (yinz-register-workers (hash "history" history-worker))
    "#).unwrap();
    worker
        .invoke("yinz-worker-bind", vec![json!("history")])
        .unwrap();
    // Repeated real jobs must release discarded transcripts before the tracing heap's
    // allocation-count threshold is reached. Large captures can exhaust the process first.
    for refresh in 0..100 {
        worker
            .invoke(
                "yinz-worker-message",
                vec![
                    json!("history"),
                    json!(json!({"id":"history", "revision":false}).to_string()),
                ],
            )
            .unwrap_or_else(|error| panic!("refresh {refresh}: {error:#}"));
    }
    assert_eq!(replies.load(Ordering::Relaxed), 100);
    #[cfg(target_os = "linux")]
    {
        let status =
            std::fs::read_to_string(format!("/proc/{}/status", worker.process_id())).unwrap();
        let rss_kib: usize = status
            .lines()
            .find_map(|line| line.strip_prefix("VmRSS:"))
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            rss_kib < 128 * 1024,
            "history worker retained discarded transcripts: {rss_kib} KiB RSS"
        );
    }
}

#[test]
fn large_image_frames_fit_transport_and_keep_the_worker_healthy() {
    use super::protocol::{Output, Response};
    use yinz_tile::ui_components::png_transmit_sequence;
    let png = vec![255; crate::MAX_PNG_BYTES];
    let expected = png_transmit_sequence(1, &png);
    let frame = protocol::STEEL_CODEC
        .encode_json(&Response::Finished(Ok(Output::RenderBeforeLoad(
            expected.clone(),
        ))))
        .unwrap();
    assert!(frame.len() < super::MAX_FRAME);
    assert!(
        frame.len() < 64 * 1024 * 1024,
        "image fits application IPC too"
    );
    let decoded: Response = protocol::STEEL_CODEC
        .read_json(&mut Cursor::new(frame))
        .unwrap();
    assert!(
        matches!(decoded, Response::Finished(Ok(Output::RenderBeforeLoad(text))) if text == expected)
    );

    let mut worker = super::WorkerRuntime::new(&binary(), Ok).unwrap();
    worker.eval("(define opened 0) (define (pipe message) (set! opened (+ opened 1)) #t) (define (render rows columns) (yinz-ui-image-png 1 (make-bytes 8388608 255)))").unwrap();
    let pid = worker.process_id();
    for opened in 1..=12 {
        assert_eq!(worker.render(24, 80).unwrap().frame.unwrap(), expected);
        assert!(
            worker
                .pipe(serde_json::json!({"name":"open"}))
                .unwrap()
                .render_requested
        );
        assert_eq!(worker.value("opened").unwrap(), opened);
        assert_eq!(worker.process_id(), pid);
    }
}

#[test]
fn layout_diagnostics_never_read_tiled_or_floating_contents_files() {
    use serde_json::json;
    let directory = tempfile::tempdir().unwrap();
    let fifo = directory.path().join("contents.fifo");
    let path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let mut worker = super::WorkerRuntime::new(&binary(), |_| {
        panic!("layout diagnostics must not call the host")
    })
    .unwrap();
    // With no writer, opening this FIFO would block until the supervisor kills the worker.
    for pane in [
        format!("pane contents_file={:?};", fifo.to_str().unwrap()),
        format!(
            "floating_panes {{ pane contents_file={:?}; }};",
            fifo.to_str().unwrap()
        ),
    ] {
        assert_eq!(
            worker
                .invoke(
                    "yinz-format-layout-error",
                    vec![json!(format!("layout {{ {pane} }}"))]
                )
                .unwrap(),
            ""
        );
        assert_eq!(worker.eval("(+ 40 2)").unwrap().values, ["42"]);
    }
}

#[test]
fn worker_keeps_state_and_transports_host_commands_and_errors() {
    use serde_json::json;
    let mut worker = super::WorkerRuntime::new(&binary(), |value| {
        if value == json!("fail") {
            anyhow::bail!("permission denied");
        }
        Ok(value)
    })
    .unwrap();
    let pid = worker.process_id();
    worker
        .set_server_metadata(crate::ServerMetadata {
            binary: "/opt/yinz/bin/yinz".into(),
            session: Some("worker-session".into()),
            incarnation: None,
        })
        .unwrap();
    assert_eq!(
        worker.invoke("yinz-server-session", vec![]).unwrap(),
        json!("worker-session")
    );
    assert_eq!(
        worker.invoke("yinz-server-incarnation", vec![]).unwrap(),
        serde_json::Value::Null
    );
    worker
        .eval_with_path(
            "(define x 40)",
            Some(std::path::Path::new("builtin:example.scm")),
        )
        .unwrap();
    assert_eq!(worker.eval("(+ x 2)").unwrap().values, ["42"]);
    assert_eq!(
        worker
            .eval("(yinz-command 18446744073709551615)")
            .unwrap()
            .values,
        ["18446744073709551615"]
    );
    assert!(worker
        .eval("(display \"before\") (yinz-command \"fail\")")
        .is_err());
    assert_eq!(worker.take_output().unwrap(), "before");
    assert_eq!(
        worker.eval(r#"(with-handler (lambda (error) (error-object-message error)) (yinz-command "fail"))"#).unwrap().values,
        [r#""permission denied""#]
    );
    assert_eq!(
        worker.eval(r#"(yinz-command "echo")"#).unwrap().values,
        [r#""echo""#]
    );
    assert_eq!(worker.process_id(), pid);
    worker.eval("(define (load config) (set! x (hash-ref config \"x\"))) (define (update event) #t) (define (render rows columns) (display x))").unwrap();
    worker.load(json!({"x": 12}), false).unwrap();
    assert!(worker.update(json!({})).unwrap().render_requested);
    assert_eq!(worker.render(10, 20).unwrap().frame.unwrap(), "12");
    worker
        .eval("(define (render rows columns) (yinz-log \"worker diagnostic\") \"frame\")")
        .unwrap();
    assert_eq!(worker.render(10, 20).unwrap().frame.unwrap(), "frame");
    assert_eq!(worker.take_logs().unwrap(), "worker diagnostic\n");
}

#[test]
fn worker_returns_deferred_text_settled_during_the_same_render() {
    let mut worker = super::WorkerRuntime::new(&binary(), Ok).unwrap();
    worker
        .eval(
            r#"(define render-calls 0)
               (define (render rows columns)
                 (set! render-calls (+ render-calls 1))
                 (yinz-then "ready" (lambda (s) s)))"#,
        )
        .unwrap();
    assert_eq!(worker.render(10, 20).unwrap().frame.unwrap(), "ready");
    assert_eq!(worker.render(10, 20).unwrap().frame.unwrap(), "ready");
    assert_eq!(worker.value("render-calls").unwrap(), 1);

    worker
        .eval(
            r#"(define (render rows columns)
                 (set! render-calls (+ render-calls 1))
                 (yinz-then "fresh" (lambda (s) s)))
               (yinz-request-render)"#,
        )
        .unwrap();
    assert_eq!(worker.render(10, 20).unwrap().frame.unwrap(), "fresh");
    assert_eq!(worker.value("render-calls").unwrap(), 2);
    worker.unload().unwrap();
    assert_eq!(worker.render(10, 20).unwrap().frame.unwrap(), "");
    assert_eq!(worker.value("render-calls").unwrap(), 2);
}

#[test]
fn worker_retains_previous_frame_until_deferred_render_completes() {
    let mut worker = super::WorkerRuntime::new(&binary(), Ok).unwrap();
    worker
        .eval(
            r#"(define render-calls 0)
               (define frame "previous")
               (define (render rows columns)
                 (set! render-calls (+ render-calls 1))
                 frame)"#,
        )
        .unwrap();
    assert_eq!(worker.render(10, 20).unwrap().frame.unwrap(), "previous");
    worker
        .eval("(set! frame (yinz-deferred)) (yinz-request-render)")
        .unwrap();
    assert_eq!(worker.render(10, 20).unwrap().frame.unwrap(), "previous");
    assert_eq!(worker.render(10, 20).unwrap().frame.unwrap(), "previous");
    assert_eq!(worker.value("render-calls").unwrap(), 2);
    worker.eval("(yinz-resolve! frame \"completed\")").unwrap();
    assert_eq!(worker.render(10, 20).unwrap().frame.unwrap(), "completed");
    assert_eq!(worker.render(10, 20).unwrap().frame.unwrap(), "completed");
    assert_eq!(worker.value("render-calls").unwrap(), 2);
}

#[test]
fn worker_cancellation_kills_infinite_bytecode_and_reaps_process() {
    use std::sync::mpsc;
    use std::time::Duration;
    let (send, receive) = mpsc::channel();
    let mut worker = super::WorkerRuntime::new(&binary(), move |value| {
        send.send(()).unwrap();
        Ok(value)
    })
    .unwrap();
    let interrupt = worker.interruption_handle();
    let process_id = worker.process_id();
    let thread =
        std::thread::spawn(move || worker.eval("(define (spin) (spin)) (yinz-command #t) (spin)"));
    receive.recv_timeout(Duration::from_secs(10)).unwrap();
    interrupt.interrupt();
    assert!(thread.join().unwrap().is_err());
    assert_eq!(
        unsafe {
            libc::waitpid(
                process_id as libc::pid_t,
                std::ptr::null_mut(),
                libc::WNOHANG,
            )
        },
        -1
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ECHILD)
    );
    interrupt.interrupt();
}

#[test]
fn slow_host_callbacks_do_not_retire_a_waiting_worker() {
    use serde_json::json;
    use std::time::{Duration, Instant};

    let (send_deadline, deadlines) = std::sync::mpsc::channel::<Instant>();
    let mut worker = super::WorkerRuntime::new(&binary(), move |command| {
        if command == "spin" {
            return Ok(command);
        }
        // Timing is the behavior: finish the host call after the original guest deadline.
        let deadline = deadlines
            .try_recv()
            .expect("unexpected host callback without a queued deadline");
        std::thread::sleep(
            deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(50),
        );
        if command == "fail" {
            anyhow::bail!("host operation failed");
        }
        Ok(command)
    })
    .unwrap();
    worker
        .eval("(define events 0) (define (update event) (yinz-command event) (set! events (+ events 1)) #f)")
        .unwrap();
    for command in [json!({"DataApply": {}}), json!("fail")] {
        let deadline = Instant::now() + Duration::from_secs(2);
        send_deadline.send(deadline).unwrap();
        let result = worker.call_before(Operation::Update(command.clone()), deadline);
        if command == "fail" {
            let error = result.err().unwrap();
            assert!(
                error.to_string().contains("host operation failed"),
                "{error:#}"
            );
        } else {
            assert!(matches!(
                result.unwrap(),
                super::protocol::Output::Lifecycle(LifecycleResult {
                    render_requested: false,
                    ..
                })
            ));
        }
        assert_eq!(worker.value("events").unwrap(), 1);
    }
    assert_eq!(worker.eval("(+ events 1)").unwrap().values, ["2"]);
    let error = worker
        .call_before(
            Operation::Eval {
                source: "(let loop () (yinz-command \"spin\") (loop))".into(),
                path: None,
                root: None,
            },
            Instant::now() + Duration::from_millis(100),
        )
        .err()
        .unwrap();
    assert!(error.to_string().contains("deadline"), "{error:#}");
}

#[test]
fn worker_deadline_bounds_recursive_macro_expansion() {
    use std::time::{Duration, Instant};
    let mut worker = super::WorkerRuntime::new(&binary(), Ok).unwrap();
    let result = worker.call_before(
        Operation::Eval {
            source: "(define-syntax grow (syntax-rules () [(grow x) (grow (x x))])) (grow 1)"
                .into(),
            path: None,
            root: None,
        },
        Instant::now() + Duration::from_millis(100),
    );
    assert!(result.err().unwrap().to_string().contains("deadline"));
    let mut healthy = super::WorkerRuntime::new(&binary(), Ok).unwrap();
    assert_eq!(healthy.eval("(+ 1 2)").unwrap().values, ["3"]);
}

#[test]
#[cfg(not(target_os = "macos"))]
fn worker_memory_limit_contains_single_huge_native_allocation() {
    let mut worker = super::WorkerRuntime::new(&binary(), Ok).unwrap();
    let error = worker.eval("(make-string 1073741824 #\\x)").unwrap_err();
    assert!(error.to_string().contains("Steel worker"), "{error:#}");
    let mut healthy = super::WorkerRuntime::new(&binary(), Ok).unwrap();
    assert_eq!(healthy.eval("(+ 1 2)").unwrap().values, ["3"]);
}

#[test]
fn worker_imports_confined_files_and_keeps_unknown_modules_unavailable() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir(directory.path().join("helpers")).unwrap();
    std::fs::write(
        directory.path().join("helpers/value.scm"),
        "(require \"../constant.scm\") (provide answer) (define answer (+ constant 2))",
    )
    .unwrap();
    std::fs::write(
        directory.path().join("constant.scm"),
        "(provide constant) (define constant 40)",
    )
    .unwrap();
    let root = file_params(directory.path().join("main.scm"));
    let mut worker = super::WorkerRuntime::new(&binary(), Ok).unwrap();
    let pid = worker.process_id();
    assert_eq!(
        worker
            .eval_with_source_root("(require \"./helpers/value.scm\") answer", None, root)
            .unwrap()
            .values
            .last()
            .unwrap(),
        "42"
    );
    for source in [
        "(require \"/etc/passwd\")",
        "(require \"../outside.scm\")",
        "(require \"yinz-module:constant.scm\")",
        "(require-builtin steel/process)",
    ] {
        assert!(worker.eval(source).is_err(), "accepted {source}");
    }
    assert_eq!(worker.eval("answer").unwrap().values, ["42"]);
    worker.eval("(define own-location (yinz-plugin-location)) (define sibling-location (yinz-plugin-resolve \"./constant.scm\"))").unwrap();
    assert_eq!(
        worker.value("own-location").unwrap(),
        url::Url::from_file_path(directory.path().canonicalize().unwrap().join("main.scm"))
            .unwrap()
            .as_str()
    );
    assert_eq!(
        worker.value("sibling-location").unwrap(),
        url::Url::from_file_path(
            directory
                .path()
                .canonicalize()
                .unwrap()
                .join("constant.scm")
        )
        .unwrap()
        .as_str()
    );
    assert!(worker
        .eval("(yinz-plugin-resolve \"../escape.scm\")")
        .is_err());
    let diagnostic = "module path needs an explicit .scm, .ss or .sld extension";
    assert_eq!(
        worker.eval(r#"(with-handler (lambda (error) (error-object-message error)) (yinz-plugin-resolve "./constant.txt"))"#).unwrap().values,
        [format!(r#""{diagnostic}""#)]
    );
    assert_eq!(
        worker
            .eval(r#"(yinz-plugin-resolve "./constant.scm")"#)
            .unwrap()
            .values,
        [format!(
            r#""{}""#,
            worker.value("sibling-location").unwrap().as_str().unwrap()
        )]
    );
    assert_eq!(worker.process_id(), pid);

    let error = worker
        .eval(r#"(require "./constant.txt") (error "body ran")"#)
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(r#"resolve "./constant.txt" from yinz-module:main.scm: {diagnostic}"#)
    );
    assert_eq!(
        worker
            .eval(r#"(require "./helpers/value.scm") answer"#)
            .unwrap()
            .values
            .last()
            .unwrap(),
        "42"
    );
    assert_eq!(worker.process_id(), pid);
}

#[test]
fn worker_sdk_discovers_binds_and_dispatches_named_worker() {
    use serde_json::json;
    let mut worker = super::WorkerRuntime::new(&binary(), Ok).unwrap();
    worker.eval("(yinz-register-workers (hash \"probe\" (lambda (name payload) (display name) (display payload))))").unwrap();
    assert_eq!(
        worker.invoke("yinz-worker-names", vec![]).unwrap(),
        json!(["probe"])
    );
    worker
        .invoke("yinz-worker-bind", vec![json!("probe")])
        .unwrap();
    worker
        .invoke(
            "yinz-worker-message",
            vec![json!("message"), json!("payload")],
        )
        .unwrap();
    assert_eq!(worker.take_output().unwrap(), "messagepayload");
}

#[test]
fn worker_keeps_opaque_widget_state_inside_the_interpreter() {
    let mut worker = super::WorkerRuntime::new(&binary(), |_| {
        anyhow::bail!("pure render must not invoke host commands")
    })
    .unwrap();
    worker.eval("(define form (yinz-ui-form (list (yinz-ui-input \"name\" \"Name\" \"initial\")))) (define (render rows columns) (hash-ref (yinz-ui-render-buffer form (yinz-ui-coordinates 0 0 columns rows)) \"text\"))").unwrap();
    worker
        .eval("(yinz-ui-set-value! form \"name\" \"edited\")")
        .unwrap();
    let frame = worker.render(2, 30).unwrap().frame.unwrap();
    assert!(frame.contains(yinz_types::ui_components::UI_COMPONENT_DCS_PREFIX));
    assert!(worker.value("form").is_err());
    assert_eq!(
        worker.eval("(yinz-ui-value form \"name\")").unwrap().values,
        ["\"edited\""]
    );
}

#[test]
fn worker_collects_large_live_mutable_graphs_within_its_resource_budget() {
    let mut worker = super::WorkerRuntime::new(&binary(), Ok).unwrap();
    worker
        .eval("(define retained (map (lambda (n) (vector n)) (range 12000)))")
        .unwrap();
    for _ in 0..4 {
        worker
            .eval("(for-each (lambda (n) (vector n n n)) (range 30000))")
            .unwrap();
    }
    assert_eq!(
        worker
            .eval("(list (length retained) (vector-ref (list-ref retained 11999) 0))")
            .unwrap()
            .values,
        ["(12000 11999)"]
    );
}

#[test]
fn oversized_finished_render_falls_back_and_preserves_worker() {
    let mut worker = super::WorkerRuntime::new(&binary(), Ok).unwrap();
    worker.eval(super::server::tests::RENDER_SETUP).unwrap();
    let pid = worker.process_id();
    // Each NUL takes six JSON bytes, so the render fits Steel's text bound
    // while the 31-byte Finished/Ok render envelope puts it over the wire cap.
    let failure = worker.render(24, 80).unwrap_err();
    assert_eq!(failure.to_string(), "result exceeds worker transport limit: serialize Steel worker frame: Steel worker frame exceeds 96 MiB");
    assert_eq!(worker.value("renders").unwrap(), 1);
    worker
        .eval(r#"(define (render rows columns) "small frame")"#)
        .unwrap();
    assert_eq!(worker.render(24, 80).unwrap().frame.unwrap(), "small frame");
    assert_eq!(worker.process_id(), pid);
}

#[test]
fn web_sdk_worker_deferred_success_failure_and_deadline_cleanup() {
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};
    let commands = Arc::new(Mutex::new(Vec::new()));
    let output = commands.clone();
    let mut worker = super::WorkerRuntime::new(&binary(), move |command| {
        output.lock().unwrap().push(command);
        Ok(Value::Null)
    })
    .unwrap();
    worker.eval(r#"
      (define callbacks 0)
      (yinz-web-route "GET" "/later" (lambda (_) (yinz-then (yinz-wait-for-event "CustomMessage") (lambda (_) (yinz-command "GetPluginIds") (yinz-web-text "done")))))
      (yinz-web-route "GET" "/bad" (lambda (_) (error "private-worker-failure")))
      (yinz-web-route "GET" "/expire" (lambda (_) (yinz-then (yinz-agent-view (hash "op" "list")) (lambda (_) (set! callbacks (+ callbacks 1)) (yinz-web-text "late")))))
    "#).unwrap();
    worker.invoke("yinz-async-enter", vec![json!(2)]).unwrap();
    let req = |id, path: &str, deadline| json!({"id":id,"method":"HEAD","path":path,"segments":[path.trim_start_matches('/')],"deadline_ms":deadline});
    worker.web(req(1, "/later", 9_000_000_000_000u64)).unwrap();
    worker.invoke("yinz-async-enter", vec![json!(9)]).unwrap();
    worker.update(json!({"CustomMessage":["go",""]})).unwrap();
    worker.web(req(2, "/bad", 9_000_000_000_000u64)).unwrap();
    let logs = worker.take_logs().unwrap();
    assert!(logs.contains("private-worker-failure"));
    worker
        .eval("(define deadline (+ (yinz-wall-clock-ms) 1000))")
        .unwrap();
    let deadline = worker.value("deadline").unwrap().as_u64().unwrap();
    // Replace only the exposed clocks in this isolated fixture; production uses native clocks.
    worker.eval("(set! yinz-now-ms (lambda () 0))").unwrap();
    worker.web(req(3, "/expire", deadline)).unwrap();
    worker.eval("(set! yinz-now-ms (lambda () 2000))").unwrap();
    worker.update(json!({"Timer":2.0})).unwrap();
    let sent = commands.lock().unwrap().clone();
    for command in &sent {
        let raw = command
            .pointer("/__yinz_runtime/command")
            .unwrap_or(command);
        if let Some(call) = raw.get("AgentView") {
            worker.update(json!({"CustomMessage":["agent-view-response",json!({"id":call["id"],"reply":{"ok":true}}).to_string()]})).unwrap();
        }
    }
    assert_eq!(worker.value("callbacks").unwrap(), 0);
    worker
        .eval("(define pending (length (hash-keys->list %async-operations)))")
        .unwrap();
    assert_eq!(worker.value("pending").unwrap(), 0);
    let replies: Vec<_> = sent
        .iter()
        .filter_map(|c| c.pointer("/__yinz_runtime/command/HttpRespond"))
        .collect();
    assert_eq!(replies.len(), 2);
    assert!(replies[0]["response"].as_str().unwrap().contains("done"));
    assert!(!replies[1]["response"].as_str().unwrap().contains("private"));
}

#[test]
fn web_sdk_worker_timer_failures_preserve_requests_and_imported_source_logs() {
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("helper.scm"),
        "(provide sync-failure chain-failure timer-failure)\n(define (sync-failure)\n  (error \"private-sync\"))\n(define (chain-failure _)\n  (error \"private-chain\"))\n(define (timer-failure)\n  (error \"private-timer\"))").unwrap();
    let root = file_params(directory.path().join("main.scm"));
    let commands = Arc::new(Mutex::new(Vec::new()));
    let output = commands.clone();
    let mut worker = super::WorkerRuntime::new(&binary(), move |command| {
        output.lock().unwrap().push(command);
        Ok(Value::Null)
    })
    .unwrap();
    worker.eval_with_source_root(r#"
      (require "./helper.scm")
      (set! yinz-now-ms (lambda () 0))
      (define shared (yinz-deferred))
      (yinz-web-route "GET" "/sync" (lambda (_) (sync-failure)))
      (yinz-web-route "GET" "/chain" (lambda (_) (yinz-then (yinz-sleep 0) chain-failure)))
      (yinz-web-route "GET" "/timer" (lambda (_) (yinz-then (yinz-after 0 timer-failure) (lambda (_) (yinz-web-text "unexpected")))))
      (yinz-web-route "GET" "/every" (lambda (_) (yinz-every 0 timer-failure) (yinz-deferred)))
      (yinz-web-route "GET" "/wait" (lambda (_) (yinz-then shared (lambda (_) (yinz-web-text "concurrent")))))
      (yinz-web-route "GET" "/ok" (lambda (_) (yinz-web-text "healthy")))
      (define (render rows cols) "visible")
    "#, None, root).unwrap();
    let pid = worker.process_id();
    let req = |id, path: &str| json!({"id":id,"method":"GET","path":path,"segments":[path.trim_start_matches('/')],"deadline_ms":9_000_000_000_000u64});
    worker.invoke("yinz-async-enter", vec![json!(2)]).unwrap();
    for (id, path) in [(1, "/sync"), (2, "/chain"), (3, "/timer"), (4, "/every")] {
        worker.web(req(id, path)).unwrap();
    }
    worker.invoke("yinz-async-enter", vec![json!(3)]).unwrap();
    worker.web(req(5, "/wait")).unwrap();
    worker.invoke("yinz-async-enter", vec![json!(9)]).unwrap();
    worker.update(json!({"Timer":0.0})).unwrap();
    worker.update(json!({"Timer":0.0})).unwrap();
    let logs = worker.take_logs().unwrap();
    for expected in [
        "private-sync",
        "private-chain",
        "private-timer",
        "helper.scm:3",
        "helper.scm:5",
        "helper.scm:7",
    ] {
        assert!(logs.contains(expected), "missing {expected}: {logs}");
    }
    assert!(worker.take_logs().unwrap().is_empty());
    worker.eval("(yinz-resolve! shared #t)").unwrap();
    worker.tick().unwrap();
    worker.web(req(6, "/ok")).unwrap();
    assert_eq!(worker.process_id(), pid);
    assert_eq!(worker.render(10, 80).unwrap().frame.unwrap(), "visible");
    worker.eval("(define counts (list (length (hash-keys->list %async-operations)) (length (hash-keys->list %async-owners)) (length (hash-keys->list %async-timers))))").unwrap();
    assert_eq!(worker.value("counts").unwrap(), json!([0, 0, 0]));
    let sent = commands.lock().unwrap();
    let replies: Vec<_> = sent
        .iter()
        .filter_map(|c| {
            c.pointer("/__yinz_runtime/command/HttpRespond")
                .map(|r| (r, &c["__yinz_runtime"]["client"]))
        })
        .collect();
    assert_eq!(replies.len(), 6);
    for (reply, actor) in replies {
        let response: Value = serde_json::from_str(reply["response"].as_str().unwrap()).unwrap();
        let id = reply["request_id"].as_u64().unwrap();
        assert_eq!(response["status"], if id <= 4 { 500 } else { 200 });
        assert_eq!(
            *actor,
            json!(if id <= 4 {
                2
            } else if id == 5 {
                3
            } else {
                9
            })
        );
        assert!(!response.to_string().contains("private"));
        assert!(!response.to_string().contains("helper.scm"));
    }
}

#[test]
fn shared_render_prints_only_the_recipient_continuations_bytes() {
    let mut worker = super::WorkerRuntime::new(&binary(), Ok).unwrap();
    worker
        .eval(
            r#"
        (define gate (yinz-deferred))
        (define retained-port yinz-output-port)
        (define (render rows columns)
          (if (= columns 5)
              (begin (display "old")
                     (yinz-then gate (lambda (_) (yinz-raw-display "-late" retained-port) "-return")))
              (begin (yinz-raw-display "new" retained-port)
                     (yinz-resolve! gate "go")
                     "-return")))"#,
        )
        .unwrap();
    let a = serde_json::json!({"id": 1, "generation": "A"});
    let b = serde_json::json!({"id": 1, "generation": "B"});
    worker.invoke("yinz-async-enter", vec![a.clone()]).unwrap();
    assert_eq!(worker.render(1, 5).unwrap().frame.unwrap(), "");
    worker.invoke("yinz-async-enter", vec![b]).unwrap();
    assert_eq!(worker.render(1, 6).unwrap().frame.unwrap(), "new-return");
    worker.invoke("yinz-async-enter", vec![a]).unwrap();
    assert_eq!(
        worker.render(1, 5).unwrap().frame.unwrap(),
        "old-late-return"
    );
}

#[test]
fn attachment_generation_retired_render_failure_cannot_escape_into_new_recipient() {
    let mut worker = super::WorkerRuntime::new(&binary(), Ok).unwrap();
    worker
        .eval(
            r#"
      (define gate (yinz-deferred))
      (define late 0)
      (define (render rows columns)
        (cond ((= late 0)
               (set! late 1)
               (yinz-then gate (lambda (_) (set! late 2) (display "obsolete") (error "old error"))))
              (else (display "fresh-") (yinz-resolve! gate #t) "frame")))"#,
        )
        .unwrap();
    let old = serde_json::json!({"id": 4, "generation":"A"});
    let new = serde_json::json!({"id": 4, "generation":"B"});
    worker.invoke("yinz-async-enter", vec![old]).unwrap();
    assert_eq!(worker.render(2, 5).unwrap().frame.unwrap(), "");
    worker
        .retire_client(super::Actor {
            id: 4,
            generation: Some("A".into()),
        })
        .unwrap();
    worker.invoke("yinz-async-enter", vec![new]).unwrap();
    assert_eq!(worker.render(2, 5).unwrap().frame.unwrap(), "fresh-frame");
    worker
        .eval("(unless (= late 2) (error \"old callback did not settle\"))")
        .unwrap();
}

#[test]
fn attachment_generation_palette_disconnect_only_releases_its_actor() {
    let mut worker = super::WorkerRuntime::new(&binary(), Ok).unwrap();
    worker.eval(r#"
       (define callbacks '())
       (define (install label)
         (define owner (%palette-owner))
         (define scope (hash "opening" 1 "registration" "provider"))
         (define handle (%palette-remember (lambda () label) scope owner))
         (define task (vector scope owner #f #f (hash "cancel" (lambda () (set! callbacks (cons label callbacks)))) #f %async-actor))
         (set! %palette-tasks (hash-insert %palette-tasks (%palette-task-key scope owner) task))
         handle)
       (define (remaining handle) (list (hash-contains? %palette-handles handle) callbacks))
    "#).unwrap();
    let a = serde_json::json!({"id": 2, "generation":"A"});
    let b = serde_json::json!({"id": 2, "generation":"B"});
    worker.invoke("yinz-async-enter", vec![a.clone()]).unwrap();
    let old = worker
        .invoke("install", vec![serde_json::json!("old")])
        .unwrap();
    worker.invoke("yinz-async-enter", vec![b]).unwrap();
    let new = worker
        .invoke("install", vec![serde_json::json!("new")])
        .unwrap();
    worker.invoke("yinz-async-enter", vec![a]).unwrap();
    worker
        .invoke(
            "yinz-palette-message",
            vec![serde_json::json!({"type":"disconnect"})],
        )
        .unwrap();
    assert_eq!(
        worker.invoke("remaining", vec![old]).unwrap(),
        serde_json::json!([false, ["old"]])
    );
    assert_eq!(
        worker.invoke("remaining", vec![new]).unwrap(),
        serde_json::json!([true, ["old"]])
    );
}

fn loaded(render_requested: bool) -> LifecycleResult {
    LifecycleResult {
        loaded: true,
        render_requested,
        ..Default::default()
    }
}

#[test]
fn typed_tick_returns_dirty_and_raises_pending_failure_once() {
    let mut worker = WorkerRuntime::new(&binary(), Ok).unwrap();
    let pid = worker.process_id();
    worker
        .eval(
            r#"
        (define calls 0)
        (define (load config) (void))
        (define (render rows columns)
          (set! calls (+ calls 1))
          (yinz-then "settled" (lambda (text) text)))"#,
        )
        .unwrap();
    assert_eq!(
        worker.load(serde_json::json!({}), false).unwrap(),
        loaded(false)
    );
    assert_eq!(worker.tick().unwrap(), loaded(false));
    assert_eq!(
        worker.render(1, 10).unwrap(),
        LifecycleResult {
            frame: Some("settled".into()),
            ..loaded(false)
        }
    );
    assert_eq!(worker.tick().unwrap(), loaded(true));
    assert_eq!(worker.tick().unwrap(), loaded(false));
    assert_eq!(worker.value("calls").unwrap(), 1);
    assert_eq!(worker.process_id(), pid);
    drop(worker);

    let mut worker = WorkerRuntime::new(&binary(), Ok).unwrap();
    worker
        .eval("(define gate (yinz-deferred)) (define (load config) gate)")
        .unwrap();
    assert_eq!(
        worker.load(serde_json::json!({}), false).unwrap(),
        LifecycleResult::default()
    );
    worker
        .eval(r#"(yinz-reject! gate "pending load failed") (void)"#)
        .unwrap();
    let error = worker.tick().unwrap_err();
    assert!(
        error.to_string().contains("pending load failed"),
        "{error:#}"
    );
    assert_eq!(worker.tick().unwrap(), LifecycleResult::default());
}

#[test]
fn typed_unload_status_waits_for_deferred_cleanup() {
    let mut worker = WorkerRuntime::new(&binary(), Ok).unwrap();
    worker
        .eval(
            r#"
        (define calls 0)
        (define (unload)
          (set! calls (+ calls 1))
          (yinz-wait-for-event "CustomMessage"))"#,
        )
        .unwrap();
    worker.load(serde_json::json!({}), false).unwrap();
    assert_eq!(worker.unload().unwrap(), loaded(false));
    for _ in 0..2 {
        assert_eq!(
            worker.unload_status().unwrap(),
            LifecycleResult {
                unloaded: Some(false),
                ..loaded(false)
            }
        );
    }
    worker
        .update(serde_json::json!({"CustomMessage":["done",""]}))
        .unwrap();
    assert_eq!(
        worker.unload_status().unwrap(),
        LifecycleResult {
            unloaded: Some(true),
            ..loaded(false)
        }
    );
    assert_eq!(worker.value("calls").unwrap(), 1);
}

#[test]
fn typed_cancel_rejects_pending_operations() {
    let mut worker = WorkerRuntime::new(&binary(), Ok).unwrap();
    worker
        .eval(
            r#"
        (define pending (yinz-wait-for-event "CustomMessage"))
        (define success #f)
        (define chained (yinz-then pending (lambda (_) (set! success #t))))
        (define (state) (list (vector-ref pending 1) (vector-ref pending 2)))
        (unless (yinz-pending? pending) (error "expected pending operation"))"#,
        )
        .unwrap();
    assert_eq!(worker.cancel().unwrap(), LifecycleResult::default());
    let rejected = serde_json::json!(["rejected", "operation cancelled"]);
    assert_eq!(worker.invoke("state", vec![]).unwrap(), rejected);
    worker
        .update(serde_json::json!({"CustomMessage":["late",""]}))
        .unwrap();
    worker.tick().unwrap();
    assert_eq!(worker.invoke("state", vec![]).unwrap(), rejected);
    assert_eq!(worker.value("success").unwrap(), false);
}

#[test]
fn typed_unknown_permission_preserves_request_and_returns_dirty() {
    use serde_json::json;
    use yinz_types::data::PermissionStatus::Granted;
    let (send, ids) = std::sync::mpsc::channel();
    let mut worker = WorkerRuntime::new(&binary(), move |command| {
        if let Some(id) = command
            .pointer("/__yinz_runtime/permission_id")
            .and_then(|v| v.as_str())
        {
            send.send(id.to_owned()).unwrap();
        }
        Ok(serde_json::Value::Null)
    })
    .unwrap();
    worker.invoke("yinz-async-enter", vec![json!(1)]).unwrap();
    worker
        .eval(
            r#"
        (define pending #f)
        (define (waiting?) (yinz-pending? pending))
        (define (load config)
          (set! pending (yinz-wait-for-permissions (list "ReadFiles")))
          pending)"#,
        )
        .unwrap();
    assert!(!worker.load(json!({}), false).unwrap().loaded);
    let id = ids.try_recv().unwrap();
    worker.eval("(yinz-request-render)").unwrap();
    let result = worker
        .permission_result("unknown".into(), Ok(Granted))
        .unwrap();
    assert!(result.render_requested && !result.loaded);
    assert_eq!(worker.tick().unwrap(), LifecycleResult::default());
    assert_eq!(worker.invoke("waiting?", vec![]).unwrap(), true);
    assert_eq!(
        worker.permission_result(id, Ok(Granted)).unwrap(),
        loaded(true)
    );
    assert_eq!(worker.tick().unwrap(), loaded(false));

    worker
        .eval(
            r#"
        (define failures '())
        (define caught (yinz-catch (yinz-wait-for-permissions (list "RunCommands"))
          (lambda (message) (set! failures (cons message failures)))))"#,
        )
        .unwrap();
    let id = ids.try_recv().unwrap();
    let message = "queued dispatch failed for request 392";
    worker
        .permission_result(id.clone(), Err(message.into()))
        .unwrap();
    assert_eq!(worker.value("failures").unwrap(), json!([message]));
    worker
        .permission_result(id, Err("duplicate".into()))
        .unwrap();
    assert_eq!(worker.tick().unwrap(), loaded(false));
    assert_eq!(worker.value("failures").unwrap(), json!([message]));
}

#[test]
fn typed_load_arms_void_initial_render_only_when_requested() {
    for initial in [false, true] {
        let mut worker = WorkerRuntime::new(&binary(), Ok).unwrap();
        worker.eval("(define (load config) (void))").unwrap();
        assert_eq!(
            worker.load(serde_json::json!({}), initial).unwrap(),
            loaded(initial)
        );
        assert_eq!(worker.tick().unwrap(), loaded(initial));
        assert_eq!(worker.tick().unwrap(), loaded(false));
    }
}

pub(super) fn limit_configuration(suffix: &str) -> serde_json::Value {
    serde_json::json!({"x": "\u{1b}".repeat(16_777_211) + suffix})
}

#[test]
fn load_preserves_inclusive_configuration_limit() {
    for initial in [false, true] {
        let mut worker = WorkerRuntime::new(&binary(), Ok).unwrap();
        let pid = worker.process_id();
        worker
            .eval(
                r#"
            (define calls 0)
            (define (load config)
              (unless (and (equal? (hash-keys->list config) (list "x"))
                           (equal? (hash-ref config "x")
                             (string-append (make-string 16777211 (integer->char 27)) "ABCD")))
                (error "configuration changed"))
              (set! calls (+ calls 1))
              (void))"#,
            )
            .unwrap();
        assert_eq!(
            worker.load(limit_configuration("ABCD"), initial).unwrap(),
            loaded(initial)
        );
        assert_eq!(worker.tick().unwrap(), loaded(initial));
        assert_eq!(worker.tick().unwrap(), loaded(false));
        assert_eq!(worker.value("calls").unwrap(), 1);
        assert_eq!(worker.process_id(), pid);
    }
}

#[test]
fn render_preserves_inclusive_finished_payload_limit() {
    use protocol::{Output, Response, STEEL_CODEC};
    let mut worker = WorkerRuntime::new(&binary(), Ok).unwrap();
    let pid = worker.process_id();
    worker
        .eval(
            r#"
        (define calls 0)
        (define (render rows columns)
          (set! calls (+ calls 1))
          (if (= rows 1) "small"
              (string-append (make-string 16777210 (integer->char 0))
                             (if (= rows 2) "ABCDE" "ABCDEF"))))"#,
        )
        .unwrap();
    assert_eq!(
        worker.render(1, 80).unwrap(),
        LifecycleResult {
            frame: Some("small".into()),
            ..Default::default()
        }
    );
    assert_eq!(worker.value("calls").unwrap(), 1);
    worker.load(serde_json::json!({}), false).unwrap();
    let result = worker.render(2, 80).unwrap();
    assert!(result.loaded && !result.render_requested && result.unloaded.is_none());
    let bytes = result.frame.as_ref().unwrap().as_bytes();
    assert_eq!(bytes.len(), 16_777_215);
    assert!(bytes[..16_777_210].iter().all(|b| *b == 0));
    assert_eq!(&bytes[16_777_210..], b"ABCDE");
    let frame = STEEL_CODEC
        .encode_json(&Response::Finished(Ok(Output::render(result).unwrap())))
        .unwrap();
    assert_eq!(frame.len(), 100_663_300);
    assert_eq!(frame[..4], [6, 0, 0, 0]);
    drop(frame);
    assert_eq!(worker.value("calls").unwrap(), 2);
    assert_eq!(worker.process_id(), pid);
    assert_eq!(worker.render(3,80).unwrap_err().to_string(), "result exceeds worker transport limit: serialize Steel worker frame: Steel worker frame exceeds 96 MiB");
    assert_eq!(worker.value("calls").unwrap(), 3);
    assert_eq!(worker.render(1, 80).unwrap().frame.unwrap(), "small");
    assert_eq!(worker.value("calls").unwrap(), 4);
    assert_eq!(worker.process_id(), pid);
}

#[test]
fn worker_source_failures_preserve_limits_origins_and_recovery() {
    use std::{fs, os::unix::ffi::OsStrExt};
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("plugin");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(directory.path().join("outside.scm"), "(void)").unwrap();
    std::os::unix::fs::symlink("../outside.scm", root.join("link.scm")).unwrap();
    let fifo = std::ffi::CString::new(root.join("pipe.scm").as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    fs::File::create(root.join("big.scm"))
        .unwrap()
        .set_len(crate::MAX_SOURCE_BYTES as u64 + 1)
        .unwrap();

    let mut worker = super::WorkerRuntime::new(&binary(), |_| panic!("entry body ran")).unwrap();
    let pid = worker.process_id();
    let source = r#"(require "./sub/helper.scm") (yinz-command "body")"#;
    let mut params = Some(file_params(root.join("main.scm")));
    for (path, cause) in [
        ("../../outside.scm", "module path escapes source root"),
        (
            "./bad.txt",
            "module path needs an explicit .scm, .ss or .sld extension",
        ),
        ("../link.scm", "module symlink escapes plugin source root"),
        ("../pipe.scm", "module is not a regular file"),
        ("../big.scm", "module source exceeds 8 MiB"),
        ("./missing.scm", "resolve imported module"),
    ] {
        fs::write(root.join("sub/helper.scm"), format!("(require {path:?})")).unwrap();
        let error = if let Some(params) = params.take() {
            let super::EvalError::Evaluation(error) = worker
                .eval_with_source_root(source, None, params)
                .unwrap_err()
            else {
                panic!("expected import failure");
            };
            error
        } else {
            worker.eval(source).unwrap_err()
        };
        assert!(
            error.to_string().starts_with(&format!(
                "resolve {path:?} from yinz-module:sub/helper.scm: {cause}"
            )),
            "{error:#}"
        );
    }
    assert!(worker
        .eval(r#"(require "yinz-module:unknown.scm")"#)
        .is_err());
    for index in 0..65 {
        fs::write(
            root.join(format!("depth{index}.scm")),
            format!("(require \"./depth{}.scm\")", index + 1),
        )
        .unwrap();
    }
    assert_eq!(
        worker
            .eval(r#"(require "./depth0.scm") (yinz-command "body")"#)
            .unwrap_err()
            .to_string(),
        "module import depth exceeds 64"
    );
    let mut imports = String::new();
    for index in 0..1024 {
        fs::write(root.join(format!("{index}.scm")), "(void)").unwrap();
        imports.push_str(&format!("(require \"./{index}.scm\")\n"));
    }
    imports.push_str(r#"(yinz-command "body")"#);
    assert_eq!(
        worker.eval(&imports).unwrap_err().to_string(),
        r#"resolve "./1023.scm" from yinz-module:main.scm: module graph exceeds 64 MiB or 1024 modules"#
    );
    fs::write(root.join("fresh.sld"), "(provide fresh) (define fresh 42)").unwrap();
    assert_eq!(
        worker
            .eval(r#"(require "./fresh.sld") fresh"#)
            .unwrap()
            .values
            .last()
            .unwrap(),
        "42"
    );
    assert_eq!(worker.process_id(), pid);
}

#[test]
fn worker_root_identity_and_diagnostics_survive_later_evals() {
    use serde_json::json;
    use yinz_types::input::{
        git_plugin::{GitPlugin, GitRevision},
        layout::RunPluginLocation,
    };
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path().join("nested");
    let entry = dir.join("main.scm");
    let repo = GitPlugin {
        repo: "https://example.org/reader.git".into(),
        entrypoint: "nested/main.scm".into(),
        revision: Some(GitRevision::Commit("a".repeat(40))),
    };
    for imported in [false, true] {
        let mut worker = super::WorkerRuntime::new(&binary(), Ok).unwrap();
        let pid = worker.process_id();
        let missing = "(yinz-plugin-location)";
        assert!(worker
            .eval(missing)
            .unwrap_err()
            .to_string()
            .contains("Steel plugin has no source root"));
        let bad = file_params(directory.path().join("missing/entry.scm"));
        let super::EvalError::Setup(error) = worker
            .eval_with_source_root("(define ran 1)", None, bad)
            .unwrap_err()
        else {
            panic!("expected setup failure");
        };
        assert_eq!(error.to_string(), "resolve plugin source root");
        assert_eq!(error.chain().count(), 2);
        assert!(worker.value("ran").is_err());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("helper.scm"),
            "(provide explode)\n(define (explode _)\n  (error \"dependency failure\"))",
        )
        .unwrap();
        let params = super::SourceParams {
            entry: entry.clone(),
            repository_root: Some(directory.path().into()),
            location: RunPluginLocation::Git(repo.clone()),
        };
        let source = if imported {
            "(require \"./helper.scm\") (define (load config) (yinz-then (yinz-sleep 0) explode))"
        } else {
            "(define (load config)\n  (yinz-then (yinz-sleep 0)\n    (lambda (_) (error \"entry failure\"))))"
        };
        worker
            .eval_with_source_root(source, Some(std::path::Path::new("display.scm")), params)
            .unwrap();
        let conflict = file_params(dir.join("other.scm"));
        assert!(matches!(
            worker.eval_with_source_root("(define ran 2)", None, conflict),
            Err(super::EvalError::Setup(_))
        ));
        assert!(worker.value("ran").is_err());
        worker.eval(r#"(define own (yinz-plugin-location)) (define sibling (yinz-plugin-resolve "./helper.scm"))"#).unwrap();
        assert_eq!(worker.value("own").unwrap(), repo.descriptor());
        let mut sibling = repo.clone();
        sibling.entrypoint = "nested/helper.scm".into();
        assert_eq!(worker.value("sibling").unwrap(), sibling.descriptor());
        let error = worker
            .eval(r#"(yinz-plugin-resolve "./missing.scm")"#)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("resolve confined plugin target: "),
            "{error}"
        );
        worker.load(json!({}), false).unwrap();
        let error = worker.update(json!({"Timer":0.0})).unwrap_err().to_string();
        let expected = if imported {
            "helper.scm:3:"
        } else {
            "display.scm:3:"
        };
        assert!(error.contains(expected), "{error}");
        assert_eq!(worker.process_id(), pid);
    }
}
