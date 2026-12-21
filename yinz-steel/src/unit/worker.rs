use super::protocol::{self, Operation, Request};
use super::protocol::{Arm, Finished};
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
    if let Some(binary) = std::env::var_os("YINZ_STEEL_REFERENCE") {
        return binary.into();
    }
    let target = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("target/debug");
    let example = target.join("examples/worker");
    assert!(example.is_file(), "build the isolated worker with cargo build -p yinz-steel --example worker --features test-support, or use cargo x test");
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
    let mut worker = super::WorkerRuntime::historical(move |_, _, command| {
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
    "#).unwrap().result.unwrap();
    worker
        .invoke("yinz-worker-bind", vec![json!("history")])
        .unwrap()
        .result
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
            .unwrap()
            .result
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
        .encode_json(&Response::Finished(Finished::empty(Arm::Ok(
            Output::RenderBeforeLoad(expected.clone()),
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
        matches!(decoded, Response::Finished(Finished { result:Arm::Ok(Output::RenderBeforeLoad(text)), .. }) if text == expected)
    );

    let mut worker = super::WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
    worker.eval("(define opened 0) (define (pipe message) (set! opened (+ opened 1)) #t) (define (render rows columns) (yinz-ui-image-png 1 (make-bytes 8388608 255)))").unwrap().result.unwrap();
    let pid = worker.process_id();
    for opened in 1..=12 {
        assert_eq!(
            worker
                .render(24, 80)
                .unwrap()
                .result
                .unwrap()
                .frame
                .unwrap(),
            expected
        );
        assert!(
            worker
                .pipe(serde_json::json!({"name":"open"}))
                .unwrap()
                .result
                .unwrap()
                .render_requested
        );
        assert_eq!(worker.value("opened").unwrap().result.unwrap(), opened);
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
    let mut worker = super::WorkerRuntime::historical(|_, _, _| {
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
                .unwrap()
                .result
                .unwrap(),
            ""
        );
        assert_eq!(worker.eval("(+ 40 2)").unwrap().result.unwrap(), ["42"]);
    }
}

#[test]
fn worker_keeps_state_and_transports_host_commands_and_errors() {
    use serde_json::json;
    let mut worker = super::WorkerRuntime::historical(|_, _, value| {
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
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker
            .invoke("yinz-server-session", vec![])
            .unwrap()
            .result
            .unwrap(),
        json!("worker-session")
    );
    assert_eq!(
        worker
            .invoke("yinz-server-incarnation", vec![])
            .unwrap()
            .result
            .unwrap(),
        serde_json::Value::Null
    );
    worker
        .eval_with_path(
            "(define x 40)",
            Some(std::path::Path::new("builtin:example.scm")),
        )
        .unwrap()
        .result
        .unwrap();
    assert_eq!(worker.eval("(+ x 2)").unwrap().result.unwrap(), ["42"]);
    assert_eq!(
        worker
            .eval("(yinz-command 18446744073709551615)")
            .unwrap()
            .result
            .unwrap(),
        ["18446744073709551615"]
    );
    let failed = worker
        .eval("(display \"before\") (yinz-command \"fail\")")
        .unwrap();
    assert!(failed.result.is_err());
    assert_eq!(failed.output, "before");
    assert_eq!(
        worker.eval(r#"(with-handler (lambda (error) (error-object-message error)) (yinz-command "fail"))"#).unwrap().result.unwrap(),
        [r#""permission denied""#]
    );
    assert_eq!(
        worker
            .eval(r#"(yinz-command "echo")"#)
            .unwrap()
            .result
            .unwrap(),
        [r#""echo""#]
    );
    assert_eq!(worker.process_id(), pid);
    worker.eval("(define (load config) (set! x (hash-ref config \"x\"))) (define (update event) #t) (define (render rows columns) (display x))").unwrap().result.unwrap();
    worker
        .load(json!({"x": 12}), false)
        .unwrap()
        .result
        .unwrap();
    assert!(
        worker
            .update(json!({}))
            .unwrap()
            .result
            .unwrap()
            .render_requested
    );
    assert_eq!(
        worker
            .render(10, 20)
            .unwrap()
            .result
            .unwrap()
            .frame
            .unwrap(),
        "12"
    );
    worker
        .eval("(define (render rows columns) (yinz-log \"worker diagnostic\") \"frame\")")
        .unwrap()
        .result
        .unwrap();
    let rendered = worker.render(10, 20).unwrap();
    assert_eq!(rendered.result.unwrap().frame.unwrap(), "frame");
    assert_eq!(rendered.logs, "worker diagnostic\n");
}

#[test]
fn worker_returns_deferred_text_settled_during_the_same_render() {
    let mut worker = super::WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
    worker
        .eval(
            r#"(define render-calls 0)
               (define (render rows columns)
                 (set! render-calls (+ render-calls 1))
                 (yinz-then "ready" (lambda (s) s)))"#,
        )
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker
            .render(10, 20)
            .unwrap()
            .result
            .unwrap()
            .frame
            .unwrap(),
        "ready"
    );
    assert_eq!(
        worker
            .render(10, 20)
            .unwrap()
            .result
            .unwrap()
            .frame
            .unwrap(),
        "ready"
    );
    assert_eq!(worker.value("render-calls").unwrap().result.unwrap(), 1);

    worker
        .eval(
            r#"(define (render rows columns)
                 (set! render-calls (+ render-calls 1))
                 (yinz-then "fresh" (lambda (s) s)))
               (yinz-request-render)"#,
        )
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker
            .render(10, 20)
            .unwrap()
            .result
            .unwrap()
            .frame
            .unwrap(),
        "fresh"
    );
    assert_eq!(worker.value("render-calls").unwrap().result.unwrap(), 2);
    worker.unload().unwrap().result.unwrap();
    assert_eq!(
        worker
            .render(10, 20)
            .unwrap()
            .result
            .unwrap()
            .frame
            .unwrap(),
        ""
    );
    assert_eq!(worker.value("render-calls").unwrap().result.unwrap(), 2);
}

#[test]
fn worker_retains_previous_frame_until_deferred_render_completes() {
    let mut worker = super::WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
    worker
        .eval(
            r#"(define render-calls 0)
               (define frame "previous")
               (define (render rows columns)
                 (set! render-calls (+ render-calls 1))
                 frame)"#,
        )
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker
            .render(10, 20)
            .unwrap()
            .result
            .unwrap()
            .frame
            .unwrap(),
        "previous"
    );
    worker
        .eval("(set! frame (yinz-deferred)) (yinz-request-render)")
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker
            .render(10, 20)
            .unwrap()
            .result
            .unwrap()
            .frame
            .unwrap(),
        "previous"
    );
    assert_eq!(
        worker
            .render(10, 20)
            .unwrap()
            .result
            .unwrap()
            .frame
            .unwrap(),
        "previous"
    );
    assert_eq!(worker.value("render-calls").unwrap().result.unwrap(), 2);
    worker
        .eval("(yinz-resolve! frame \"completed\")")
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker
            .render(10, 20)
            .unwrap()
            .result
            .unwrap()
            .frame
            .unwrap(),
        "completed"
    );
    assert_eq!(
        worker
            .render(10, 20)
            .unwrap()
            .result
            .unwrap()
            .frame
            .unwrap(),
        "completed"
    );
    assert_eq!(worker.value("render-calls").unwrap().result.unwrap(), 2);
}

#[test]
fn worker_cancellation_kills_infinite_bytecode_and_reaps_process() {
    use std::sync::mpsc;
    use std::time::Duration;
    let (send, receive) = mpsc::channel();
    let mut worker = super::WorkerRuntime::historical(move |_, _, value| {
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
    let mut worker = super::WorkerRuntime::historical(move |_, _, command| {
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
        .unwrap().result.unwrap();
    for command in [json!({"DataApply": {}}), json!("fail")] {
        let deadline = Instant::now() + Duration::from_secs(2);
        send_deadline.send(deadline).unwrap();
        let result = worker.call_before(Operation::Update(command.clone()), deadline);
        if command == "fail" {
            let error = result.unwrap().result.unwrap_err();
            assert!(
                error.to_string().contains("host operation failed"),
                "{error:#}"
            );
        } else {
            assert!(matches!(
                result.unwrap().result.unwrap(),
                super::protocol::Output::Lifecycle(LifecycleResult {
                    render_requested: false,
                    ..
                })
            ));
        }
        assert_eq!(worker.value("events").unwrap().result.unwrap(), 1);
    }
    assert_eq!(worker.eval("(+ events 1)").unwrap().result.unwrap(), ["2"]);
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
    let mut worker = super::WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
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
    let mut healthy = super::WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
    assert_eq!(healthy.eval("(+ 1 2)").unwrap().result.unwrap(), ["3"]);
}

#[test]
#[cfg(not(target_os = "macos"))]
fn worker_memory_limit_contains_single_huge_native_allocation() {
    let mut worker = super::WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
    let error = worker.eval("(make-string 1073741824 #\\x)").unwrap_err();
    assert!(error.to_string().contains("Steel worker"), "{error:#}");
    let mut healthy = super::WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
    assert_eq!(healthy.eval("(+ 1 2)").unwrap().result.unwrap(), ["3"]);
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
    let mut worker = super::WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
    let pid = worker.process_id();
    assert_eq!(
        worker
            .eval_with_source_root("(require \"./helpers/value.scm\") answer", None, root)
            .unwrap()
            .result
            .unwrap()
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
        assert!(
            worker.eval(source).unwrap().result.is_err(),
            "accepted {source}"
        );
    }
    assert_eq!(worker.eval("answer").unwrap().result.unwrap(), ["42"]);
    worker.eval("(define own-location (yinz-plugin-location)) (define sibling-location (yinz-plugin-resolve \"./constant.scm\"))").unwrap().result.unwrap();
    assert_eq!(
        worker.value("own-location").unwrap().result.unwrap(),
        url::Url::from_file_path(directory.path().canonicalize().unwrap().join("main.scm"))
            .unwrap()
            .as_str()
    );
    assert_eq!(
        worker.value("sibling-location").unwrap().result.unwrap(),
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
        .unwrap()
        .result
        .is_err());
    let diagnostic = "module path needs an explicit .scm, .ss or .sld extension";
    assert_eq!(
        worker.eval(r#"(with-handler (lambda (error) (error-object-message error)) (yinz-plugin-resolve "./constant.txt"))"#).unwrap().result.unwrap(),
        [format!(r#""{diagnostic}""#)]
    );
    assert_eq!(
        worker
            .eval(r#"(yinz-plugin-resolve "./constant.scm")"#)
            .unwrap()
            .result
            .unwrap(),
        [format!(
            r#""{}""#,
            worker
                .value("sibling-location")
                .unwrap()
                .result
                .unwrap()
                .as_str()
                .unwrap()
        )]
    );
    assert_eq!(worker.process_id(), pid);

    let error = worker
        .eval(r#"(require "./constant.txt") (error "body ran")"#)
        .unwrap()
        .result
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(r#"resolve "./constant.txt" from yinz-module:main.scm: {diagnostic}"#)
    );
    assert_eq!(
        worker
            .eval(r#"(require "./helpers/value.scm") answer"#)
            .unwrap()
            .result
            .unwrap()
            .last()
            .unwrap(),
        "42"
    );
    assert_eq!(worker.process_id(), pid);
}

#[test]
fn worker_sdk_discovers_binds_and_dispatches_named_worker() {
    use serde_json::json;
    let mut worker = super::WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
    worker.eval("(yinz-register-workers (hash \"probe\" (lambda (name payload) (display name) (display payload))))").unwrap().result.unwrap();
    assert_eq!(
        worker
            .invoke("yinz-worker-names", vec![])
            .unwrap()
            .result
            .unwrap(),
        json!(["probe"])
    );
    assert_eq!(quiet(worker.describe_names().unwrap()), ["probe"]);
    worker
        .invoke("yinz-worker-bind", vec![json!("probe")])
        .unwrap()
        .result
        .unwrap();
    let message = worker
        .invoke(
            "yinz-worker-message",
            vec![json!("message"), json!("payload")],
        )
        .unwrap();
    message.result.unwrap();
    assert_eq!(message.output, "messagepayload");
}

#[test]
fn worker_keeps_opaque_widget_state_inside_the_interpreter() {
    let mut worker = super::WorkerRuntime::historical(|_, _, _| {
        anyhow::bail!("pure render must not invoke host commands")
    })
    .unwrap();
    worker.eval("(define form (yinz-ui-form (list (yinz-ui-input \"name\" \"Name\" \"initial\")))) (define (render rows columns) (hash-ref (yinz-ui-render-buffer form (yinz-ui-coordinates 0 0 columns rows)) \"text\"))").unwrap().result.unwrap();
    worker
        .eval("(yinz-ui-set-value! form \"name\" \"edited\")")
        .unwrap()
        .result
        .unwrap();
    let frame = worker.render(2, 30).unwrap().result.unwrap().frame.unwrap();
    assert!(frame.contains(yinz_types::ui_components::UI_COMPONENT_DCS_PREFIX));
    assert!(worker.value("form").unwrap().result.is_err());
    assert_eq!(
        worker
            .eval("(yinz-ui-value form \"name\")")
            .unwrap()
            .result
            .unwrap(),
        ["\"edited\""]
    );
}

#[test]
fn worker_collects_large_live_mutable_graphs_within_its_resource_budget() {
    let mut worker = super::WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
    worker
        .eval("(define retained (map (lambda (n) (vector n)) (range 12000)))")
        .unwrap()
        .result
        .unwrap();
    for _ in 0..4 {
        worker
            .eval("(for-each (lambda (n) (vector n n n)) (range 30000))")
            .unwrap()
            .result
            .unwrap();
    }
    assert_eq!(
        worker
            .eval("(list (length retained) (vector-ref (list-ref retained 11999) 0))")
            .unwrap()
            .result
            .unwrap(),
        ["(12000 11999)"]
    );
}

#[test]
fn oversized_finished_render_falls_back_and_preserves_worker() {
    let mut worker = super::WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
    worker
        .eval(super::server::tests::RENDER_SETUP)
        .unwrap()
        .result
        .unwrap();
    let pid = worker.process_id();
    // Each NUL takes six JSON bytes, so the render fits Steel's text bound
    // while the 31-byte Finished/Ok/Text envelope puts it over the wire cap.
    let failure = worker.render(24, 80).unwrap().result.unwrap_err();
    assert_eq!(failure.to_string(), "result exceeds worker transport limit: serialize Steel worker frame: Steel worker frame exceeds 96 MiB");
    assert_eq!(worker.value("renders").unwrap().result.unwrap(), 1);
    worker
        .eval(r#"(define (render rows columns) "small frame")"#)
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker
            .render(24, 80)
            .unwrap()
            .result
            .unwrap()
            .frame
            .unwrap(),
        "small frame"
    );
    assert_eq!(worker.process_id(), pid);
}

#[test]
fn web_sdk_worker_deferred_success_failure_and_deadline_cleanup() {
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};
    let commands = Arc::new(Mutex::new(Vec::new()));
    let output = commands.clone();
    let mut worker = super::WorkerRuntime::historical(move |actor, _, command| {
        output.lock().unwrap().push((actor, command));
        Ok(Value::Null)
    })
    .unwrap();
    worker.eval(r#"
      (define callbacks 0)
      (yinz-web-route "GET" "/later" (lambda (_) (yinz-then (yinz-wait-for-event "CustomMessage") (lambda (_) (yinz-command "GetPluginIds") (yinz-web-text "done")))))
      (yinz-web-route "GET" "/bad" (lambda (_) (error "private-worker-failure")))
      (yinz-web-route "GET" "/expire" (lambda (_) (yinz-then (yinz-agent-view (hash "op" "list")) (lambda (_) (set! callbacks (+ callbacks 1)) (yinz-web-text "late")))))
    "#).unwrap().result.unwrap();
    let mut logs = String::new();
    let step = worker.invoke("yinz-async-enter", vec![json!(2)]).unwrap();
    step.result.unwrap();
    logs.push_str(&step.logs);
    let req = |id, path: &str, deadline| json!({"id":id,"method":"HEAD","path":path,"segments":[path.trim_start_matches('/')],"deadline_ms":deadline});
    let step = worker.web(req(1, "/later", 9_000_000_000_000u64)).unwrap();
    step.result.unwrap();
    logs.push_str(&step.logs);
    let step = worker.invoke("yinz-async-enter", vec![json!(9)]).unwrap();
    step.result.unwrap();
    logs.push_str(&step.logs);
    let step = worker.update(json!({"CustomMessage":["go",""]})).unwrap();
    step.result.unwrap();
    logs.push_str(&step.logs);
    let step = worker.web(req(2, "/bad", 9_000_000_000_000u64)).unwrap();
    step.result.unwrap();
    logs.push_str(&step.logs);

    assert!(logs.contains("private-worker-failure"));
    worker
        .eval("(define deadline (+ (yinz-wall-clock-ms) 1000))")
        .unwrap()
        .result
        .unwrap();
    let deadline = worker
        .value("deadline")
        .unwrap()
        .result
        .unwrap()
        .as_u64()
        .unwrap();
    // Replace only the exposed clocks in this isolated fixture; production uses native clocks.
    worker
        .eval("(set! yinz-now-ms (lambda () 0))")
        .unwrap()
        .result
        .unwrap();
    worker
        .web(req(3, "/expire", deadline))
        .unwrap()
        .result
        .unwrap();
    worker
        .eval("(set! yinz-now-ms (lambda () 2000))")
        .unwrap()
        .result
        .unwrap();
    worker.update(json!({"Timer":2.0})).unwrap().result.unwrap();
    let sent = commands.lock().unwrap().clone();
    for (actor, raw) in &sent {
        if raw == "GetPluginIds" || raw.pointer("/HttpRespond/request_id") == Some(&json!(1)) {
            assert_eq!(actor.as_ref().unwrap().id, 2);
        }
        if let Some(call) = raw.get("AgentView") {
            worker.update(json!({"CustomMessage":["agent-view-response",json!({"id":call["id"],"reply":{"ok":true}}).to_string()]})).unwrap().result.unwrap();
        }
    }
    assert_eq!(worker.value("callbacks").unwrap().result.unwrap(), 0);
    worker
        .eval("(define pending (length (hash-keys->list %async-operations)))")
        .unwrap()
        .result
        .unwrap();
    assert_eq!(worker.value("pending").unwrap().result.unwrap(), 0);
    let replies: Vec<_> = sent
        .iter()
        .filter_map(|(_, c)| c.pointer("/HttpRespond"))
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
    let mut worker = super::WorkerRuntime::historical(move |actor, _, command| {
        output.lock().unwrap().push((actor, command));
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
    "#, None, root).unwrap().result.unwrap();
    let pid = worker.process_id();
    let req = |id, path: &str| json!({"id":id,"method":"GET","path":path,"segments":[path.trim_start_matches('/')],"deadline_ms":9_000_000_000_000u64});
    let mut logs = String::new();
    let step = worker.invoke("yinz-async-enter", vec![json!(2)]).unwrap();
    step.result.unwrap();
    logs.push_str(&step.logs);
    for (id, path) in [(1, "/sync"), (2, "/chain"), (3, "/timer"), (4, "/every")] {
        let step = worker.web(req(id, path)).unwrap();
        step.result.unwrap();
        logs.push_str(&step.logs);
    }
    let step = worker.invoke("yinz-async-enter", vec![json!(3)]).unwrap();
    step.result.unwrap();
    logs.push_str(&step.logs);
    let step = worker.web(req(5, "/wait")).unwrap();
    step.result.unwrap();
    logs.push_str(&step.logs);
    let step = worker.invoke("yinz-async-enter", vec![json!(9)]).unwrap();
    step.result.unwrap();
    logs.push_str(&step.logs);
    let step = worker.update(json!({"Timer":0.0})).unwrap();
    step.result.unwrap();
    logs.push_str(&step.logs);
    let step = worker.update(json!({"Timer":0.0})).unwrap();
    step.result.unwrap();
    logs.push_str(&step.logs);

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
    let quiet = worker.value("%async-loaded").unwrap();
    quiet.result.unwrap();
    assert!(quiet.logs.is_empty());
    worker
        .eval("(yinz-resolve! shared #t)")
        .unwrap()
        .result
        .unwrap();
    worker.tick().unwrap().result.unwrap();
    worker.web(req(6, "/ok")).unwrap().result.unwrap();
    assert_eq!(worker.process_id(), pid);
    assert_eq!(
        worker
            .render(10, 80)
            .unwrap()
            .result
            .unwrap()
            .frame
            .unwrap(),
        "visible"
    );
    worker.eval("(define counts (list (length (hash-keys->list %async-operations)) (length (hash-keys->list %async-owners)) (length (hash-keys->list %async-timers))))").unwrap().result.unwrap();
    assert_eq!(
        worker.value("counts").unwrap().result.unwrap(),
        json!([0, 0, 0])
    );
    let sent = commands.lock().unwrap();
    let replies: Vec<_> = sent
        .iter()
        .filter_map(|(actor, c)| {
            c.get("HttpRespond")
                .map(|r| (r, actor.as_ref().unwrap().id))
        })
        .collect();
    assert_eq!(replies.len(), 6);
    for (reply, actor) in replies {
        let response: Value = serde_json::from_str(reply["response"].as_str().unwrap()).unwrap();
        let id = reply["request_id"].as_u64().unwrap();
        assert_eq!(response["status"], if id <= 4 { 500 } else { 200 });
        assert_eq!(
            actor,
            if id <= 4 {
                2
            } else if id == 5 {
                3
            } else {
                9
            }
        );
        assert!(!response.to_string().contains("private"));
        assert!(!response.to_string().contains("helper.scm"));
    }
}

#[test]
fn shared_render_prints_only_the_recipient_continuations_bytes() {
    let mut worker = super::WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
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
        .unwrap().result.unwrap();
    let a = serde_json::json!({"id": 1, "generation": "A"});
    let b = serde_json::json!({"id": 1, "generation": "B"});
    worker
        .invoke("yinz-async-enter", vec![a.clone()])
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker.render(1, 5).unwrap().result.unwrap().frame.unwrap(),
        ""
    );
    worker
        .invoke("yinz-async-enter", vec![b])
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker.render(1, 6).unwrap().result.unwrap().frame.unwrap(),
        "new-return"
    );
    worker
        .invoke("yinz-async-enter", vec![a])
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker.render(1, 5).unwrap().result.unwrap().frame.unwrap(),
        "old-late-return"
    );
}

#[test]
fn attachment_generation_retired_render_failure_cannot_escape_into_new_recipient() {
    let mut worker = super::WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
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
        .unwrap()
        .result
        .unwrap();
    let old = serde_json::json!({"id": 4, "generation":"A"});
    let new = serde_json::json!({"id": 4, "generation":"B"});
    worker
        .invoke("yinz-async-enter", vec![old])
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker.render(2, 5).unwrap().result.unwrap().frame.unwrap(),
        ""
    );
    worker
        .retire_client(super::Actor {
            id: 4,
            generation: Some("A".into()),
        })
        .unwrap()
        .result
        .unwrap();
    worker
        .invoke("yinz-async-enter", vec![new])
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker.render(2, 5).unwrap().result.unwrap().frame.unwrap(),
        "fresh-frame"
    );
    worker
        .eval("(unless (= late 2) (error \"old callback did not settle\"))")
        .unwrap()
        .result
        .unwrap();
}

#[test]
fn attachment_generation_palette_disconnect_only_releases_its_actor() {
    let mut worker = super::WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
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
    "#).unwrap().result.unwrap();
    let a = serde_json::json!({"id": 2, "generation":"A"});
    let b = serde_json::json!({"id": 2, "generation":"B"});
    worker
        .invoke("yinz-async-enter", vec![a.clone()])
        .unwrap()
        .result
        .unwrap();
    let old = worker
        .invoke("install", vec![serde_json::json!("old")])
        .unwrap()
        .result
        .unwrap();
    worker
        .invoke("yinz-async-enter", vec![b])
        .unwrap()
        .result
        .unwrap();
    let new = worker
        .invoke("install", vec![serde_json::json!("new")])
        .unwrap()
        .result
        .unwrap();
    worker
        .invoke("yinz-async-enter", vec![a])
        .unwrap()
        .result
        .unwrap();
    worker
        .invoke(
            "yinz-palette-message",
            vec![serde_json::json!({"type":"disconnect"})],
        )
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker
            .invoke("remaining", vec![old])
            .unwrap()
            .result
            .unwrap(),
        serde_json::json!([false, ["old"]])
    );
    assert_eq!(
        worker
            .invoke("remaining", vec![new])
            .unwrap()
            .result
            .unwrap(),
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
    let mut worker = WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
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
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker
            .load(serde_json::json!({}), false)
            .unwrap()
            .result
            .unwrap(),
        loaded(false)
    );
    assert_eq!(worker.tick().unwrap().result.unwrap(), loaded(false));
    assert_eq!(
        worker.render(1, 10).unwrap().result.unwrap(),
        LifecycleResult {
            frame: Some("settled".into()),
            ..loaded(false)
        }
    );
    assert_eq!(worker.tick().unwrap().result.unwrap(), loaded(true));
    assert_eq!(worker.tick().unwrap().result.unwrap(), loaded(false));
    assert_eq!(worker.value("calls").unwrap().result.unwrap(), 1);
    assert_eq!(worker.process_id(), pid);
    drop(worker);

    let mut worker = WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
    worker
        .eval("(define gate (yinz-deferred)) (define (load config) gate)")
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker
            .load(serde_json::json!({}), false)
            .unwrap()
            .result
            .unwrap(),
        LifecycleResult::default()
    );
    worker
        .eval(r#"(yinz-reject! gate "pending load failed") (void)"#)
        .unwrap()
        .result
        .unwrap();
    let error = worker.tick().unwrap().result.unwrap_err();
    assert!(
        error.to_string().contains("pending load failed"),
        "{error:#}"
    );
    assert_eq!(
        worker.tick().unwrap().result.unwrap(),
        LifecycleResult::default()
    );
}

#[test]
fn typed_unload_status_waits_for_deferred_cleanup() {
    let mut worker = WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
    worker
        .eval(
            r#"
        (define calls 0)
        (define (unload)
          (set! calls (+ calls 1))
          (yinz-wait-for-event "CustomMessage"))"#,
        )
        .unwrap()
        .result
        .unwrap();
    worker
        .load(serde_json::json!({}), false)
        .unwrap()
        .result
        .unwrap();
    assert_eq!(worker.unload().unwrap().result.unwrap(), loaded(false));
    for _ in 0..2 {
        assert_eq!(
            worker.unload_status().unwrap().result.unwrap(),
            LifecycleResult {
                unloaded: Some(false),
                ..loaded(false)
            }
        );
    }
    worker
        .update(serde_json::json!({"CustomMessage":["done",""]}))
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker.unload_status().unwrap().result.unwrap(),
        LifecycleResult {
            unloaded: Some(true),
            ..loaded(false)
        }
    );
    assert_eq!(worker.value("calls").unwrap().result.unwrap(), 1);
}

#[test]
fn typed_cancel_rejects_pending_operations() {
    let mut worker = WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
    worker
        .eval(
            r#"
        (define pending (yinz-wait-for-event "CustomMessage"))
        (define success #f)
        (define chained (yinz-then pending (lambda (_) (set! success #t))))
        (define (state) (list (vector-ref pending 1) (vector-ref pending 2)))
        (unless (yinz-pending? pending) (error "expected pending operation"))"#,
        )
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker.cancel().unwrap().result.unwrap(),
        LifecycleResult::default()
    );
    let rejected = serde_json::json!(["rejected", "operation cancelled"]);
    assert_eq!(
        worker.invoke("state", vec![]).unwrap().result.unwrap(),
        rejected
    );
    worker
        .update(serde_json::json!({"CustomMessage":["late",""]}))
        .unwrap()
        .result
        .unwrap();
    worker.tick().unwrap().result.unwrap();
    assert_eq!(
        worker.invoke("state", vec![]).unwrap().result.unwrap(),
        rejected
    );
    assert_eq!(worker.value("success").unwrap().result.unwrap(), false);
}

#[test]
fn typed_unknown_permission_preserves_request_and_returns_dirty() {
    use serde_json::json;
    use yinz_types::data::PermissionStatus::Granted;
    let (send, ids) = std::sync::mpsc::channel();
    let mut worker = WorkerRuntime::historical(move |_, id, command| {
        if let Some(id) = id {
            assert!(command.get("RequestPluginPermissions").is_some());
            send.send(id).unwrap();
        }
        Ok(serde_json::Value::Null)
    })
    .unwrap();
    worker
        .invoke("yinz-async-enter", vec![json!(1)])
        .unwrap()
        .result
        .unwrap();
    worker
        .eval(
            r#"
        (define pending #f)
        (define (waiting?) (yinz-pending? pending))
        (define (load config)
          (set! pending (yinz-wait-for-permissions (list "ReadFiles")))
          pending)"#,
        )
        .unwrap()
        .result
        .unwrap();
    assert!(
        !worker
            .load(json!({}), false)
            .unwrap()
            .result
            .unwrap()
            .loaded
    );
    let id = ids.try_recv().unwrap();
    worker
        .eval("(yinz-request-render)")
        .unwrap()
        .result
        .unwrap();
    let result = worker
        .permission_result("unknown".into(), Ok(Granted))
        .unwrap()
        .result
        .unwrap();
    assert!(result.render_requested && !result.loaded);
    assert_eq!(
        worker.tick().unwrap().result.unwrap(),
        LifecycleResult::default()
    );
    assert_eq!(
        worker.invoke("waiting?", vec![]).unwrap().result.unwrap(),
        true
    );
    assert_eq!(
        worker
            .permission_result(id, Ok(Granted))
            .unwrap()
            .result
            .unwrap(),
        loaded(true)
    );
    assert_eq!(worker.tick().unwrap().result.unwrap(), loaded(false));

    worker
        .eval(
            r#"
        (define failures '())
        (define caught (yinz-catch (yinz-wait-for-permissions (list "RunCommands"))
          (lambda (message) (set! failures (cons message failures)))))"#,
        )
        .unwrap()
        .result
        .unwrap();
    let id = ids.try_recv().unwrap();
    let message = "queued dispatch failed for request 392";
    worker
        .permission_result(id.clone(), Err(message.into()))
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker.value("failures").unwrap().result.unwrap(),
        json!([message])
    );
    worker
        .permission_result(id, Err("duplicate".into()))
        .unwrap()
        .result
        .unwrap();
    assert_eq!(worker.tick().unwrap().result.unwrap(), loaded(false));
    assert_eq!(
        worker.value("failures").unwrap().result.unwrap(),
        json!([message])
    );
}

#[test]
fn typed_load_arms_void_initial_render_only_when_requested() {
    for initial in [false, true] {
        let mut worker = WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
        worker
            .eval("(define (load config) (void))")
            .unwrap()
            .result
            .unwrap();
        assert_eq!(
            worker
                .load(serde_json::json!({}), initial)
                .unwrap()
                .result
                .unwrap(),
            loaded(initial)
        );
        assert_eq!(worker.tick().unwrap().result.unwrap(), loaded(initial));
        assert_eq!(worker.tick().unwrap().result.unwrap(), loaded(false));
    }
}

pub(super) fn limit_configuration(suffix: &str) -> serde_json::Value {
    serde_json::json!({"x": "\u{1b}".repeat(16_777_211) + suffix})
}

#[test]
fn load_preserves_inclusive_configuration_limit() {
    for initial in [false, true] {
        let mut worker = WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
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
            .unwrap()
            .result
            .unwrap();
        assert_eq!(
            worker
                .load(limit_configuration("ABCD"), initial)
                .unwrap()
                .result
                .unwrap(),
            loaded(initial)
        );
        assert_eq!(worker.tick().unwrap().result.unwrap(), loaded(initial));
        assert_eq!(worker.tick().unwrap().result.unwrap(), loaded(false));
        assert_eq!(worker.value("calls").unwrap().result.unwrap(), 1);
        assert_eq!(worker.process_id(), pid);
    }
}

#[test]
fn render_preserves_inclusive_finished_payload_limit() {
    use protocol::{Output, STEEL_CODEC};
    let mut worker = WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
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
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        worker.render(1, 80).unwrap().result.unwrap(),
        LifecycleResult {
            frame: Some("small".into()),
            ..Default::default()
        }
    );
    assert_eq!(worker.value("calls").unwrap().result.unwrap(), 1);
    worker
        .load(serde_json::json!({}), false)
        .unwrap()
        .result
        .unwrap();
    let result = worker.render(2, 80).unwrap().result.unwrap();
    assert!(result.loaded && !result.render_requested && result.unloaded.is_none());
    let bytes = result.frame.as_ref().unwrap().as_bytes();
    assert_eq!(bytes.len(), 16_777_215);
    assert!(bytes[..16_777_210].iter().all(|b| *b == 0));
    assert_eq!(&bytes[16_777_210..], b"ABCDE");
    // Measure the standalone #392 result independently of the bundled encoding.
    let frame = STEEL_CODEC
        .encode_json(&json!({"Finished":{"Ok":Output::render(result).unwrap()}}))
        .unwrap();
    assert_eq!(frame.len(), 100_663_300);
    assert_eq!(frame[..4], [6, 0, 0, 0]);
    drop(frame);
    assert_eq!(worker.value("calls").unwrap().result.unwrap(), 2);
    assert_eq!(worker.process_id(), pid);
    assert_eq!(worker.render(3,80).unwrap().result.unwrap_err().to_string(), "result exceeds worker transport limit: serialize Steel worker frame: Steel worker frame exceeds 96 MiB");
    assert_eq!(worker.value("calls").unwrap().result.unwrap(), 3);
    assert_eq!(
        worker.render(1, 80).unwrap().result.unwrap().frame.unwrap(),
        "small"
    );
    assert_eq!(worker.value("calls").unwrap().result.unwrap(), 4);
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

    let mut worker = super::WorkerRuntime::historical(|_, _, _| panic!("entry body ran")).unwrap();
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
                .unwrap()
                .result
                .unwrap_err()
            else {
                panic!("expected import failure");
            };
            error
        } else {
            worker.eval(source).unwrap().result.unwrap_err()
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
        .unwrap()
        .result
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
            .unwrap()
            .result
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
        worker
            .eval(&imports)
            .unwrap()
            .result
            .unwrap_err()
            .to_string(),
        r#"resolve "./1023.scm" from yinz-module:main.scm: module graph exceeds 64 MiB or 1024 modules"#
    );
    fs::write(root.join("fresh.sld"), "(provide fresh) (define fresh 42)").unwrap();
    assert_eq!(
        worker
            .eval(r#"(require "./fresh.sld") fresh"#)
            .unwrap()
            .result
            .unwrap()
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
        let mut worker = super::WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
        let pid = worker.process_id();
        let missing = "(yinz-plugin-location)";
        assert!(worker
            .eval(missing)
            .unwrap()
            .result
            .unwrap_err()
            .to_string()
            .contains("Steel plugin has no source root"));
        let bad = file_params(directory.path().join("missing/entry.scm"));
        let super::EvalError::Setup(error) = worker
            .eval_with_source_root("(define ran 1)", None, bad)
            .unwrap()
            .result
            .unwrap_err()
        else {
            panic!("expected setup failure");
        };
        assert_eq!(error.to_string(), "resolve plugin source root");
        assert_eq!(error.chain().count(), 2);
        assert!(worker.value("ran").unwrap().result.is_err());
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
            .unwrap()
            .result
            .unwrap();
        let conflict = file_params(dir.join("other.scm"));
        assert!(matches!(
            worker
                .eval_with_source_root("(define ran 2)", None, conflict)
                .unwrap()
                .result,
            Err(super::EvalError::Setup(_))
        ));
        assert!(worker.value("ran").unwrap().result.is_err());
        worker.eval(r#"(define own (yinz-plugin-location)) (define sibling (yinz-plugin-resolve "./helper.scm"))"#).unwrap().result.unwrap();
        assert_eq!(
            worker.value("own").unwrap().result.unwrap(),
            repo.descriptor()
        );
        let mut sibling = repo.clone();
        sibling.entrypoint = "nested/helper.scm".into();
        assert_eq!(
            worker.value("sibling").unwrap().result.unwrap(),
            sibling.descriptor()
        );
        let error = worker
            .eval(r#"(yinz-plugin-resolve "./missing.scm")"#)
            .unwrap()
            .result
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("resolve confined plugin target: "),
            "{error}"
        );
        worker.load(json!({}), false).unwrap().result.unwrap();
        let error = worker
            .update(json!({"Timer":0.0}))
            .unwrap()
            .result
            .unwrap_err()
            .to_string();
        let expected = if imported {
            "helper.scm:3:"
        } else {
            "display.scm:3:"
        };
        assert!(error.contains(expected), "{error}");
        assert_eq!(worker.process_id(), pid);
    }
}

use super::Outcome;
use serde_json::json;

const MIB: usize = 1024 * 1024;
const LIMIT: &str = "result exceeds worker transport limit: serialize Steel worker frame: Steel worker frame exceeds 96 MiB";

fn owned(source: &str) -> (tempfile::TempDir, WorkerRuntime, Outcome<Vec<String>>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("main.scm");
    std::fs::write(&path, source).unwrap();
    let mut worker =
        WorkerRuntime::historical(|_, _, command| panic!("unexpected {command}")).unwrap();
    worker.frames = Some(vec![]);
    let eval = worker
        .eval_with_source_root(source, Some(&path), file_params(path.clone()))
        .unwrap()
        .map_result(|r| r.map_err(super::EvalError::into_error));
    (dir, worker, eval)
}

fn quiet<T>(outcome: Outcome<T>) -> T {
    assert!(outcome.output.is_empty() && outcome.logs.is_empty());
    outcome.result.unwrap()
}

fn frames(worker: &mut WorkerRuntime, tags: &[&str]) {
    let seen = std::mem::take(worker.frames.as_mut().unwrap());
    assert!(seen.iter().all(|(_, len)| (1..=96 * MIB).contains(len)));
    assert_eq!(
        seen.iter().map(|(tag, _)| *tag).collect::<Vec<_>>(),
        tags,
        "{seen:?}"
    );
}

fn repeated(text: &str, len: usize, byte: u8) {
    assert_eq!(text.len(), len);
    assert!(text.bytes().all(|b| b == byte));
}

fn recovered(worker: &mut WorkerRuntime, pid: u32, runs: usize) {
    assert_eq!(quiet(worker.value("runs").unwrap()), runs);
    frames(worker, &["call", "finished"]);
    assert_eq!(worker.process_id(), pid);
}

#[test]
fn worker_capture_failure_and_recovery() {
    let (_dir, mut worker, eval) = owned(
        r#"
(define runs 0)
(define (update event)
  (set! runs (+ runs 1))
  (display "before")
  (yinz-log "diagnostic")
  (error "Timer failed"))
(define (render rows cols) "clean")"#,
    );
    quiet(eval);
    let pid = worker.process_id();
    frames(&mut worker, &["call", "finished"]);
    let outcome = worker.update(json!({"Timer":0.0})).unwrap();
    frames(&mut worker, &["call", "finished"]);
    assert_eq!(outcome.output, "before");
    assert_eq!(outcome.logs, "diagnostic\n");
    let error = outcome.result.unwrap_err().to_string();
    assert!(
        error.contains("Timer failed") && error.contains("main.scm:7"),
        "{error}"
    );
    recovered(&mut worker, pid, 1);
    assert_eq!(
        quiet(worker.render(10, 80).unwrap()).frame.unwrap(),
        "clean"
    );
}

#[test]
fn worker_capture_limits_and_recovery() {
    let (_dir, mut worker, eval) = owned(
        r#"
(define runs 0)
(define (update event)
  (set! runs (+ runs 1))
  (display (make-string 16777211 (integer->char 0)))
  (yinz-log "separate") #t)"#,
    );
    quiet(eval);
    let pid = worker.process_id();
    frames(&mut worker, &["call", "finished"]);
    let outcome = worker.update(json!({"Timer":0.0})).unwrap();
    assert!(outcome.result.unwrap().render_requested);
    repeated(&outcome.output, 16777211, 0);
    assert_eq!(outcome.logs, "separate\n");
    frames(&mut worker, &["call", "display"]);
    recovered(&mut worker, pid, 1);
    let refused = Some("unable to write string to port");
    let cases = [
        (
            r#"(display (make-string 16777216 #\x)) (yinz-log "tag")"#,
            16 * MIB,
            4,
            None,
        ),
        (
            r#"(display "kept") (yinz-log "tag") (display (make-string 16777213 #\x))"#,
            4,
            4,
            refused,
        ),
        (
            r#"(display "kept") (yinz-log (make-string 4194303 #\x))"#,
            4,
            4 * MIB,
            None,
        ),
        (
            r#"(display "kept") (yinz-log (make-string 4194304 #\x))"#,
            4,
            4 * MIB,
            refused,
        ),
        (
            r#"(display (make-string 16777216 (integer->char 0))) (yinz-log (make-string 4194303 (integer->char 0)))"#,
            16 * MIB,
            4 * MIB,
            Some(LIMIT),
        ),
    ];
    for (i, (source, display, logs, err)) in cases.into_iter().enumerate() {
        let outcome = worker
            .eval(&format!("(set! runs (+ runs 1)) {source}"))
            .unwrap();
        let fallback = err == Some(LIMIT);
        assert_eq!(outcome.eval_limit, fallback);
        match err {
            Some(message) => assert!(outcome.result.unwrap_err().to_string().contains(message)),
            None => {
                outcome.result.unwrap();
            },
        }
        let byte = if fallback { 0 } else { b'x' };
        if display == 4 {
            assert_eq!(outcome.output, "kept");
        } else {
            repeated(&outcome.output, display, byte);
        }
        assert_eq!(outcome.logs.len(), logs);
        if logs == 4 {
            assert_eq!(outcome.logs, "tag\n");
        } else if err == refused {
            // The body filled the entire port before the separate newline write.
            repeated(&outcome.logs, logs, byte);
        } else {
            repeated(outcome.logs.strip_suffix('\n').unwrap(), logs - 1, byte);
        }
        frames(
            &mut worker,
            &["call", if fallback { "display" } else { "finished" }],
        );
        recovered(&mut worker, pid, i + 2);
    }
}

#[test]
fn worker_callback_port_budgets_and_recovery() {
    let (_dir, mut worker, eval) = owned(
        r#"
(define armed #f) (define runs 0) (define emissions 0)
(define enter-original yinz-async-enter)
(set! yinz-async-enter (lambda (actor)
 (when armed (set! armed #f) (set! emissions (+ emissions 1)) (display (make-string 1 (integer->char 0))))
 (enter-original actor)))
(define (write-n n) (display (make-string n #\x)))
(define (render rows cols) "fresh")
(define (charge) (yinz-log (make-string 4194303 #\z)))
(define (more) (yinz-log "over") (set! runs 100))
(define (caught) (with-handler (lambda (e) (display "ok")) (write-n 3)))"#,
    );
    quiet(eval);
    let pid = worker.process_id();
    {
        let mut g = worker.group();
        assert!(g.eval(&" ".repeat(crate::MAX_SOURCE_BYTES + 1)).is_err());
        let out = g.invoke("write-n", vec![json!(16777214)]).unwrap();
        out.result.unwrap();
        repeated(&out.output, 16777214, b'x');
        let out = g.invoke("caught", vec![]).unwrap();
        out.result.unwrap();
        assert_eq!(out.output, "ok");
        assert!(g
            .invoke("write-n", vec![json!(1)])
            .unwrap()
            .result
            .unwrap_err()
            .to_string()
            .contains("unable to write"));
        assert_eq!(quiet(g.render(10, 80).unwrap()).frame.unwrap(), "fresh");
        let out = g.invoke("write-n", vec![json!(1)]).unwrap();
        out.result.unwrap();
        assert_eq!(out.output, "x");
        let out = g.invoke("charge", vec![]).unwrap();
        out.result.unwrap();
        assert_eq!(out.logs.len(), 4 * MIB);
        assert!(g.eval(&" ".repeat(crate::MAX_SOURCE_BYTES + 1)).is_err());
        quiet(g.tick().unwrap());
        assert!(g.invoke("more", vec![]).unwrap().result.is_err());
    }
    assert_eq!(quiet(worker.value("runs").unwrap()), 0);
    for k in [2, 3] {
        let mut g = worker.group();
        quiet(g.eval("(set! armed #t)").unwrap());
        quiet(g.tick().unwrap());
        drop(g);
        let mut g = worker.group();
        let enter = g.invoke("yinz-async-enter", vec![json!(1)]).unwrap();
        enter.result.unwrap();
        assert_eq!(enter.output, "\0");
        assert!(enter.logs.is_empty());
        g.frames = Some(vec![]);
        let out=g.eval(&format!(r#"(begin (set! runs (+ runs 1)) (display (make-string 16777205 (integer->char 0))) (display (make-string {k} #\x)) 42)"#)).unwrap();
        frames(&mut g, &["call", "display"]);
        assert_eq!(
            r#"{"Finished":{"Ok":{"Eval":{"values":["42"],"output":""}}}}"#.len(),
            58
        );
        assert_eq!(58 + 6 * 16777206 + k, 96 * MIB + k - 2);
        assert_eq!(out.eval_limit, k == 3);
        if k == 2 {
            assert_eq!(out.result.unwrap(), ["42"]);
        } else {
            assert_eq!(out.result.unwrap_err().to_string(), LIMIT);
        }
        assert!(out.logs.is_empty());
        repeated(&out.output[..16777205], 16777205, 0);
        repeated(&out.output[16777205..], k, b'x');
        quiet(g.tick().unwrap());
        drop(g);
        let mut g = worker.group();
        quiet(g.invoke("yinz-async-enter", vec![json!(1)]).unwrap());
        assert_eq!(
            quiet(
                g.eval("(if (and (= runs emissions) (not armed)) runs -1)")
                    .unwrap()
            ),
            [(k - 1).to_string()]
        );
        quiet(g.tick().unwrap());
        assert_eq!(g.process_id(), pid);
    }
}

#[test]
fn worker_render_direct_text_at_frame_limit_and_one_over() {
    let (_dir, mut worker, eval) = owned(
        r#"
(yinz-declare-pane)
(define runs 0)
(define saved yinz-async-lifecycle)
(set! yinz-async-lifecycle (lambda (kind hook args cleanup)
 (if (equal? kind "render")
  (begin (set! runs (+ runs 1)) (display "outside") (yinz-log "tag")
         (make-string (+ 100663264 runs) #\a))
  (saved kind hook args cleanup))))"#,
    );
    quiet(eval);
    let pid = worker.process_id();
    assert_eq!(
        quiet(
            worker
                .invoke("yinz-pane-declared?", vec![json!({})])
                .unwrap()
        ),
        true
    );
    quiet(worker.invoke("yinz-async-enter", vec![json!(1)]).unwrap());
    assert_eq!(quiet(worker.load(json!({}), true).unwrap()), loaded(true));
    worker.frames = Some(vec![]);
    assert_eq!(r#"{"Finished":{"Ok":{"Text":""}}}"#.len(), 31);
    for n in [1, 2] {
        let out = worker.render(10, 80).unwrap();
        assert_eq!(out.output, "outside");
        assert_eq!(out.logs, "tag\n");
        if n == 1 {
            let result = out.result.unwrap();
            assert!(result.loaded);
            repeated(&result.frame.unwrap(), 100663265, b'a');
            assert_eq!(worker.frames.as_ref().unwrap()[1].1, 100663294);
            frames(&mut worker, &["call", "prefix", "reference"]);
        } else {
            assert_eq!(out.result.unwrap_err().to_string(), LIMIT);
            frames(&mut worker, &["call", "finished"]);
        }
        recovered(&mut worker, pid, n);
    }
    // The prefix would fit with one byte to spare. The standalone render
    // would exceed its limit by one byte, even with no captures.
    super::client::tests::reject_render_pair(
        protocol::Output::RenderLoaded("a".repeat(100_663_266)),
        String::new(),
    );
}

fn sdk_render(sizes: &[(usize, usize)]) {
    let (_dir, mut worker, eval) = owned(
        r#"
(define runs 0)
(define (render rows cols)
 (set! runs (+ runs 1))
 (yinz-log (make-string 2097152 (integer->char 0)))
 (string-append (make-string rows (integer->char 0)) (make-string cols #\x)))"#,
    );
    quiet(eval);
    let pid = worker.process_id();
    worker.frames = Some(vec![]);
    for (i, &(r, c)) in sizes.iter().enumerate() {
        let out = worker.render(r, c).unwrap();
        assert!(out.output.is_empty());
        repeated(out.logs.strip_suffix('\n').unwrap(), 2 * MIB, 0);
        if 31 + 6 * r + c <= 96 * MIB {
            let result = out.result.unwrap();
            assert!(!result.loaded);
            let text = result.frame.unwrap();
            repeated(&text[..r], r, 0);
            repeated(&text[r..], c, b'x');
            frames(&mut worker, &["call", "compact"]);
        } else {
            assert_eq!(out.result.unwrap_err().to_string(), LIMIT);
            frames(&mut worker, &["call", "finished"]);
        }
        recovered(&mut worker, pid, i + 1);
    }
}

#[test]
fn worker_render_and_log_fit_together() {
    sdk_render(&[(15 * MIB, 0)]);
    // Only compaction makes this aggregate fit. A prefix is redundant.
    super::client::tests::reject_render_pair(
        protocol::Output::RenderBeforeLoad("\0".repeat(15 * MIB)),
        "\0".repeat(2 * MIB) + "\n",
    );
}
#[test]
fn worker_render_text_at_frame_limit_and_one_over() {
    sdk_render(&[(16777210, 5), (16777211, 0)]);
}

fn capture_source(size: usize, printable: bool) -> String {
    let log = if printable {
        r"(make-string 3145728 #\l)"
    } else {
        "(make-string 2097152 (integer->char 0))"
    };
    format!(
        r#"
(begin (yinz-declare-pane) (void))
(define runs 0)
(define (send)
  (set! runs (+ runs 1))
  (display (make-string 1048576 #\d))
  (yinz-log {log})
  (make-string {size} (integer->char 0)))"#
    )
}

fn captured<T>(out: Outcome<T>, printable: bool) -> anyhow::Result<T> {
    repeated(&out.output, MIB, b'd');
    let logs = out.logs.strip_suffix('\n').unwrap();
    if printable {
        repeated(logs, 3 * MIB, b'l');
    } else {
        repeated(logs, 2 * MIB, 0);
    }
    out.result
}

#[test]
fn worker_module_values_and_captures_fit_together() {
    for (size, printable) in [(15 * MIB, false), (31 * MIB / 2, true)] {
        let source = capture_source(size, printable) + "\n1 (string->symbol (send)) 42";
        let (_dir, mut worker, eval) = owned(&source);
        let pid = worker.process_id();
        let values = captured(eval, printable).unwrap();
        assert_eq!(values.len(), 3);
        assert_eq!(values[0], "1");
        repeated(&values[1], size, 0);
        assert_eq!(values[2], "42");
        assert!(size * 6 + MIB + 128 < 96 * MIB);
        assert!(size * 6 + MIB + if printable { 3 * MIB } else { 12 * MIB } > 96 * MIB);
        frames(&mut worker, &["call", "compact"]);
        recovered(&mut worker, pid, 1);
        assert_eq!(
            quiet(
                worker
                    .invoke("yinz-pane-declared?", vec![json!({})])
                    .unwrap()
            ),
            true
        );
    }
}

#[test]
fn worker_invoke_value_and_captures_fit_together() {
    let source = capture_source(15 * MIB, false)
        + r#"
(define (over)
  (set! runs (+ runs 1)) (display "before") (yinz-log "logged")
  (make-string 16777216 (integer->char 0)))"#;
    let (_dir, mut worker, eval) = owned(&source);
    quiet(eval);
    let pid = worker.process_id();
    worker.frames = Some(vec![]);
    let value = captured(worker.invoke("send", vec![]).unwrap(), false).unwrap();
    repeated(value.as_str().unwrap(), 15 * MIB, 0);
    drop(value);
    frames(&mut worker, &["call", "compact"]);
    recovered(&mut worker, pid, 1);
    let out = worker.invoke("over", vec![]).unwrap();
    assert_eq!(out.output, "before");
    assert_eq!(out.logs, "logged\n");
    assert_eq!(out.result.unwrap_err().to_string(), LIMIT);
    frames(&mut worker, &["call", "finished"]);
    recovered(&mut worker, pid, 2);
}

#[test]
fn worker_nested_invoke_preserves_captures() {
    let source = capture_source(15 * MIB / 2, false)
        + r#"
(define (nested)
 (define s (send))
 (hash "$yinz-bytes" "AA==" "nested" (list s (hash "CompactValueString" s))))"#;
    let (_dir, mut worker, eval) = owned(&source);
    quiet(eval);
    let pid = worker.process_id();
    worker.frames = Some(vec![]);
    let value = captured(worker.invoke("nested", vec![]).unwrap(), false).unwrap();
    assert_eq!(value["$yinz-bytes"], "AA==");
    repeated(value["nested"][0].as_str().unwrap(), 15 * MIB / 2, 0);
    repeated(
        value["nested"][1]["CompactValueString"].as_str().unwrap(),
        15 * MIB / 2,
        0,
    );
    frames(&mut worker, &["call", "prefix", "reference"]);
    recovered(&mut worker, pid, 1);
}

fn expanded_error(error: &str, control: &str, byte: u8, count: usize) {
    let token = String::from_utf8(vec![byte; 77]).unwrap();
    let (start, end) = control.split_once(&token).expect("missing control error");
    assert!(!end.contains(&token));
    let message = error
        .strip_prefix(start)
        .and_then(|s| s.strip_suffix(end))
        .expect("changed source diagnostic");
    repeated(message, count, byte);
}

#[test]
fn worker_callback_error_and_captures_fit_together() {
    for (size, printable) in [(15 * MIB, false), (31 * MIB / 2, true)] {
        let source = capture_source(size, printable)
            + r#"
(define (update event)
  (error (if (= runs 0) (begin (set! runs 1) (make-string 77 (integer->char 0))) (send))))"#;
        let (_dir, mut worker, eval) = owned(&source);
        quiet(eval);
        let pid = worker.process_id();
        let timer = json!({"Timer":0.0});
        let control = worker
            .update(timer.clone())
            .unwrap()
            .result
            .unwrap_err()
            .to_string();
        assert!(control.contains("main.scm:"));
        worker.frames = Some(vec![]);
        let error = captured(worker.update(timer).unwrap(), printable)
            .unwrap_err()
            .to_string();
        expanded_error(&error, &control, 0, size);
        frames(&mut worker, &["call", "compact"]);
        recovered(&mut worker, pid, 2);
    }
}

fn render_error(over: usize) {
    let source = r#"(define runs 0)
(define (render rows cols)
 (set! runs (+ runs 1))
 (display "local")
 (yinz-log (make-string 3145728 #\l))
 (error (make-string rows #\a)))
(yinz-then 0 (lambda (_) (display "outside"))) (void)"#;
    let (_dir, mut worker, eval) = owned(source);
    quiet(eval);
    let pid = worker.process_id();
    let path = _dir.path().canonicalize().unwrap().join("main.scm");
    let control = {
        let mut other = WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
        quiet(
            other
                .eval_with_source_root(source, Some(&path), file_params(path.clone()))
                .unwrap()
                .map_result(|r| r.map_err(super::EvalError::into_error)),
        );
        other
            .render(77, 20)
            .unwrap()
            .result
            .unwrap_err()
            .to_string()
    };
    assert!(
        control.contains("main.scm:6")
            && control.contains("Steel hook yinz-async-lifecycle")
            && control.contains("(error (make-string rows"),
        "{control}"
    );
    let base = serde_json::to_vec(&json!({"Finished":{"Err":control}}))
        .unwrap()
        .len();
    let rows = 96 * MIB - base + 77 + over;
    worker.frames = Some(vec![]);
    let out = worker.render(rows, 20).unwrap();
    assert_eq!(out.output, "outside");
    repeated(out.logs.strip_suffix('\n').unwrap(), 3 * MIB, b'l');
    let error = out.result.unwrap_err().to_string();
    if over == 0 {
        expanded_error(&error, &control, b'a', rows);
        frames(&mut worker, &["call", "prefix", "reference"]);
    } else {
        assert!(error == LIMIT);
        frames(&mut worker, &["call", "finished"]);
    }
    recovered(&mut worker, pid, 1);
}

#[test]
fn worker_render_error_at_frame_limit_keeps_captures() {
    render_error(0);
}
#[test]
fn worker_render_error_over_frame_limit_keeps_fallback() {
    render_error(1);
}

#[test]
fn worker_result_prefix_preserves_owned_outcome() {
    let overhead = r#"{"Finished":{"Err":""}}"#.len();
    for extra in [0, 1] {
        let pair = super::server::tests::Pair::default();
        let size = 96 * MIB - overhead + extra;
        super::server::respond(
            &pair,
            Arm::Err(protocol::FinishedError::Message("a".repeat(size))),
            0,
            "outside".into(),
            protocol::Logs::Plain("tag\n".into()),
            protocol::Phase::Finished,
        )
        .unwrap();
        assert_eq!(*pair.flushes.lock().unwrap(), 1);
        let frames = pair.frames.lock().unwrap();
        assert_eq!(frames.len(), 2 - extra);
        for frame in frames.iter() {
            assert_eq!(&frame[..4], &((frame.len() - 4) as u32).to_be_bytes());
            assert!(frame.len() <= 96 * MIB + 4);
        }
        if extra == 0 {
            assert_eq!(frames[0].len(), 96 * MIB + 2);
            let protocol::Response::Prefix(Arm::Err(protocol::FinishedError::Message(text))) =
                serde_json::from_slice(&frames[0][4..]).unwrap()
            else {
                panic!("expected prefix")
            };
            repeated(&text, size, b'a');
        }
        let protocol::Response::Finished(finished) =
            serde_json::from_slice(&frames.last().unwrap()[4..]).unwrap()
        else {
            panic!("expected terminal")
        };
        assert_eq!(finished.output.decode(16 * MIB).unwrap(), "outside");
        assert!(matches!(finished.logs,protocol::Logs::Plain(text) if text=="tag\n"));
        if extra == 0 {
            assert!(matches!(finished.result, Arm::Prefixed));
        } else {
            assert!(
                matches!(finished.result,Arm::Err(protocol::FinishedError::Message(text)) if text==LIMIT)
            );
        }
    }
}

#[test]
fn typed_worker_ops_pending_binding_shadow() {
    use yinz_types::data::PermissionStatus::Granted;
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().canonicalize().unwrap().join("worker.scm");
    for shadow in [true, false] {
        let source = format!(
            r#"
          (define yinz-worker-pending #{})
          (define jobs '())
          (define gate (yinz-deferred))
          (yinz-register-workers (hash "task" (lambda (name payload)
            (set! jobs (append jobs (list (list name payload))))
            (if (equal? name "A") gate (void)))))
          (yinz-register-worker-events (lambda (event)
             (when (hash-contains? event "CustomMessage") (yinz-resolve! gate json-null))
             (yinz-deferred)))"#,
            if shadow { "t" } else { "f" }
        );
        std::fs::write(&entry, &source).unwrap();
        for typed in [false, true] {
            let mut w = WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
            let pid = w.process_id();
            w.eval_with_source_root(&source, Some(&entry), file_params(entry.clone()))
                .unwrap()
                .result
                .unwrap();
            let check = |w: &mut WorkerRuntime, state: LifecycleResult, expected| {
                assert_eq!(quiet(w.value("yinz-worker-pending").unwrap()), shadow);
                let busy = if typed {
                    state.busy
                } else {
                    !quiet(w.invoke("yinz-worker-ready", vec![]).unwrap())
                        .as_bool()
                        .unwrap()
                };
                assert_eq!(busy, expected);
            };
            let dispatch = |w: &mut WorkerRuntime, op, expected| {
                let state = match op {
                    Operation::BindWorker(name) if typed => quiet(w.bind_worker(name).unwrap()),
                    Operation::WorkerMessage { name, payload } if typed => {
                        quiet(w.worker_message(name, payload).unwrap())
                    },
                    Operation::WorkerEvent(event) if typed => quiet(w.worker_event(event).unwrap()),
                    legacy => {
                        let (function, args) = match legacy {
                            Operation::BindWorker(name) => ("yinz-worker-bind", vec![name.into()]),
                            Operation::WorkerMessage { name, payload } => {
                                ("yinz-worker-message", vec![name.into(), payload.into()])
                            },
                            Operation::WorkerEvent(event) => ("yinz-worker-event", vec![event]),
                            _ => unreachable!(),
                        };
                        quiet(w.invoke(function, args).unwrap());
                        LifecycleResult::default()
                    },
                };
                check(w, state, expected);
            };
            let job = |name: &str| Operation::WorkerMessage {
                name: name.into(),
                payload: "β\n".into(),
            };
            dispatch(&mut w, Operation::BindWorker("task".into()), false);
            dispatch(&mut w, job("A"), true);
            // Cross Steel's shadowed-global recycling threshold while A is pending.
            for i in 0..205 {
                quiet(w.eval(&format!("(define recycled {i})")).unwrap());
            }
            dispatch(
                &mut w,
                Operation::WorkerEvent(json!({"Visible":true})),
                true,
            );
            let tick = quiet(w.tick().unwrap());
            check(&mut w, tick, true);
            let answer = quiet(w.permission_result("unknown".into(), Ok(Granted)).unwrap());
            check(&mut w, answer, true);
            dispatch(
                &mut w,
                Operation::WorkerEvent(json!({"CustomMessage":["done",""]})),
                false,
            );
            dispatch(&mut w, job("B"), false);
            assert_eq!(
                quiet(w.value("jobs").unwrap()),
                json!([["A", "β\n"], ["B", "β\n"]])
            );
            assert_eq!(w.process_id(), pid);
        }
    }
}

#[test]
fn typed_worker_ops_settlement_and_actor() {
    use yinz_types::data::PermissionStatus::Granted;
    for shadow in [
        "",
        "(define yinz-worker-pending #t)",
        "(define yinz-worker-pending #f)",
    ] {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut w = WorkerRuntime::historical(move |actor, permission_id, command| {
            if let Some(id) = permission_id {
                assert_eq!(actor.unwrap().into_sdk(), json!(2));
                assert!(command.get("RequestPluginPermissions").is_some());
                tx.send(id).unwrap();
            }
            Ok(json!(null))
        })
        .unwrap();
        w.eval(&format!(
            r#"{shadow}
            (set! yinz-worker-ready (lambda () (error "unexpected ready")))
            (define actor #f)
            (define gate (yinz-deferred))
            (define poll yinz-async-poll)
            (yinz-register-workers (hash "task" (lambda (name payload)
              (if (equal? name "tick")
                (begin
                  (set! yinz-async-poll (lambda ()
                    (set! yinz-async-poll poll)
                    (let ((dirty (poll)))
                      (%async-enqueue %async-actor #f (lambda () (yinz-resolve! gate json-null)))
                      dirty)))
                  gate)
                (yinz-then (yinz-wait-for-permissions (list "ReadFiles"))
                  (lambda (_) (set! actor %async-actor)))))))"#
        ))
        .unwrap()
        .result
        .unwrap();
        assert!(!quiet(w.bind_worker("task".into()).unwrap()).busy);
        quiet(w.invoke("yinz-async-enter", vec![json!(2)]).unwrap());
        assert!(quiet(w.worker_message("tick".into(), "".into()).unwrap()).busy);
        assert_eq!(quiet(w.tick().unwrap()), LifecycleResult::default());
        assert!(quiet(w.worker_message("permission".into(), "".into()).unwrap()).busy);
        let id = rx.try_recv().unwrap();
        quiet(w.invoke("yinz-async-enter", vec![json!(9)]).unwrap());
        assert!(
            quiet(
                w.worker_event(json!({"PermissionRequestResult":"Granted"}))
                    .unwrap()
            )
            .busy
        );
        assert!(quiet(w.permission_result("wrong".into(), Ok(Granted)).unwrap()).busy);
        assert_eq!(quiet(w.value("actor").unwrap()), false);
        assert!(!quiet(w.permission_result(id, Ok(Granted)).unwrap()).busy);
        assert_eq!(quiet(w.value("actor").unwrap()), 2);
    }
}

#[test]
fn typed_worker_ops_event_conversion_and_rejection() {
    let mut w = WorkerRuntime::historical(|_, _, _| Ok(json!(null))).unwrap();
    w.eval(
        r#"
      (define calls 0)
      (define cache 0)
      (define waited 0)
      (define seen #f)
      (define old-cache yinz-agent-cache-event)
      (set! yinz-agent-cache-event (lambda (event) (set! cache (+ 1 cache)) (old-cache event)))
      (define (update event) (error "parent update"))
      (define gate (yinz-deferred))
      (yinz-register-workers (hash "task" (lambda (name payload)
        (if (equal? name "reject") gate
          (yinz-then (yinz-wait-for-event "WebRequestResult")
            (lambda (_) (set! waited (+ 1 waited))))))))
      (yinz-register-worker-events (lambda (event)
        (set! calls (+ 1 calls))
        (if (hash-contains? event "WebRequestResult")
          (let ((fields (hash-ref event "WebRequestResult")))
            (set! seen (list (bytes-ref (list-ref fields 2) 1) (list-ref fields 3))))
          (yinz-reject! gate "bad job"))
        #f))"#,
    )
    .unwrap()
    .result
    .unwrap();
    quiet(w.bind_worker("task".into()).unwrap());
    assert!(quiet(w.worker_message("reject".into(), "".into()).unwrap()).busy);
    let rejected = w.worker_event(json!({"Visible":true})).unwrap();
    assert!(!rejected.result.unwrap().busy);
    assert_eq!(rejected.logs, "worker failed: bad job\n");
    assert!(quiet(w.worker_message("next".into(), "".into()).unwrap()).busy);
    let marker = crate::binary::encode(&[0, 255]).unwrap();
    let event = |body| json!({"WebRequestResult":[200,{},body,marker]});
    assert!(w.worker_event(event(json!([256]))).unwrap().result.is_err());
    assert_eq!(quiet(w.value("calls").unwrap()), 1);
    assert!(!quiet(w.worker_event(event(marker.clone())).unwrap()).busy);
    assert_eq!(quiet(w.value("seen").unwrap()), json!([255, marker]));
    assert_eq!(quiet(w.value("calls").unwrap()), 2);
    assert_eq!(quiet(w.value("cache").unwrap()), 2);
    assert_eq!(quiet(w.value("waited").unwrap()), 1);
}

#[test]
fn typed_worker_ops_read_raw_pending_only_for_workers() {
    let mut w = WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
    w.eval(
        r#"(set! yinz-worker-pending (lambda () (error "called pending")))
        (yinz-register-workers (hash "task" (lambda (a b) (void))))
        (yinz-register-worker-events (lambda (_) (set! yinz-worker-pending #f)))"#,
    )
    .unwrap()
    .result
    .unwrap();
    quiet(w.invoke("yinz-worker-bind", vec!["task".into()]).unwrap());
    assert!(!quiet(w.tick().unwrap()).busy);
    assert!(quiet(w.bind_worker("task".into()).unwrap()).busy);
    assert!(quiet(w.tick().unwrap()).busy);
    assert!(!quiet(w.worker_event("Visible".into()).unwrap()).busy);
}

mod discovery_frames {
    use super::*;

    #[derive(Clone, Copy)]
    enum Callback {
        Bind,
        Message,
        Event,
    }
    use Callback::*;

    impl Callback {
        fn function(self) -> &'static str {
            match self {
                Bind => "yinz-worker-bind",
                Message => "yinz-worker-message",
                Event => "yinz-worker-event",
            }
        }

        fn typed(self, w: &mut WorkerRuntime) -> anyhow::Result<Outcome<LifecycleResult>> {
            match self {
                Bind => w.bind_worker("task".into()),
                Message => w.worker_message("job".into(), "data".into()),
                Event => w.worker_event(json!({"CustomMessage":["done",""]})),
            }
        }

        fn legacy(self, w: &mut WorkerRuntime) -> anyhow::Result<Outcome<serde_json::Value>> {
            let args = match self {
                Bind => vec![json!("task")],
                Message => vec![json!("job"), json!("data")],
                Event => vec![json!({"CustomMessage":["done",""]})],
            };
            w.invoke(self.function(), args)
        }
    }

    fn child(callback: Callback, body: &str) -> WorkerRuntime {
        let mut w = WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
        let function = callback.function();
        w.eval_with_path(
            &format!(
                r#"
            (define effects 0)
            (define gate (yinz-deferred))
            (yinz-register-workers (hash "task" (lambda (n p)
              (set! effects (+ effects 1)) gate)))
            (yinz-register-worker-events (lambda (event)
              (set! effects (+ effects 1)) (yinz-resolve! gate json-null) #f))
            (define original {function})
            (define calls 0)
            (set! {function} (lambda args
              (apply original args)
              (set! calls (+ calls 1))
              (set! %async-loaded (lambda () #t))
              (display "out")
              (yinz-log "log")
              {body}))"#
            ),
            Some(std::path::Path::new("wrapper.scm")),
        )
        .unwrap()
        .result
        .unwrap();
        if !matches!(callback, Bind) {
            quiet(Bind.typed(&mut w).unwrap());
        }
        if matches!(callback, Event) {
            assert!(quiet(Message.typed(&mut w).unwrap()).busy);
        }
        w
    }

    fn marked<T>(outcome: Outcome<T>) -> anyhow::Result<T> {
        assert_eq!(outcome.output, "out");
        assert_eq!(outcome.logs, "log\n");
        outcome.result
    }

    fn boundary(callback: Callback, over: bool) {
        let suffix = if over { "ABC" } else { "AB" };
        assert_eq!(
            34 + 6 * 16_777_210 + suffix.len(),
            100_663_296 + usize::from(over)
        );
        for typed in [false, true] {
            let mut w = child(
                callback,
                &format!(
                    r#"(list (string-append (make-string 16777210 (integer->char 0)) "{suffix}"))"#
                ),
            );
            let pid = w.process_id();
            w.frames = Some(vec![]);
            let result = if typed {
                marked(callback.typed(&mut w).unwrap()).map(|state| {
                    assert_eq!(
                        state,
                        LifecycleResult {
                            busy: matches!(callback, Message),
                            ..Default::default()
                        }
                    )
                })
            } else {
                marked(callback.legacy(&mut w).unwrap()).map(|raw| {
                    let text = raw[0].as_str().unwrap();
                    assert_eq!(text.len(), 16_777_210 + suffix.len());
                    assert!(text.ends_with(suffix));
                })
            };
            if over {
                assert_eq!(result.unwrap_err().to_string(), LIMIT);
            } else {
                result.unwrap();
            }
            if !typed && !over {
                frames(&mut w, &["call", "prefix", "reference"]);
            } else {
                frames(&mut w, &["call", "finished"]);
            }
            assert_eq!(quiet(w.value("calls").unwrap()), 1);
            assert_eq!(
                quiet(w.value("effects").unwrap()),
                match callback {
                    Bind => 0,
                    Message => 1,
                    Event => 2,
                }
            );
            assert_eq!(quiet(w.value("yinz-current-worker").unwrap()), "task");
            assert_eq!(w.process_id(), pid);
        }
    }

    #[test]
    fn typed_worker_ops_bind_frame_fit() {
        boundary(Bind, false)
    }
    #[test]
    fn typed_worker_ops_bind_frame_over() {
        boundary(Bind, true)
    }
    #[test]
    fn typed_worker_ops_message_frame_fit() {
        boundary(Message, false)
    }
    #[test]
    fn typed_worker_ops_message_frame_over() {
        boundary(Message, true)
    }
    #[test]
    fn typed_worker_ops_event_frame_fit() {
        boundary(Event, false)
    }
    #[test]
    fn typed_worker_ops_event_frame_over() {
        boundary(Event, true)
    }

    #[test]
    fn typed_worker_ops_preserve_errors_and_skip_loaded() {
        use yinz_types::data::PermissionStatus::Granted;
        for callback in [Bind, Message, Event] {
            let mut w = child(callback, "(void)");
            marked(callback.typed(&mut w).unwrap()).unwrap();
            let bridge = "Scheme value cannot cross the JSON bridge";
            assert_eq!(w.tick().unwrap().result.unwrap_err().to_string(), bridge);
            assert_eq!(
                w.permission_result("unknown".into(), Ok(Granted))
                    .unwrap()
                    .result
                    .unwrap_err()
                    .to_string(),
                bridge
            );
            let oversized = "(let loop ((i 100001) (xs (list)))
                (if (= i 0) xs (loop (- i 1) (cons 1 xs))))";
            for (body, reason) in [
                ("(lambda () 1)", bridge),
                (oversized, "JSON bridge value exceeds size limit"),
                (r#"(error "guest failure")"#, "guest failure"),
            ] {
                let mut w = child(callback, body);
                let error = marked(callback.typed(&mut w).unwrap())
                    .unwrap_err()
                    .to_string();
                assert!(error.contains(reason), "{error}");
                if reason == "guest failure" {
                    assert!(
                        error.contains(callback.function()) && error.contains("wrapper.scm"),
                        "{error}"
                    );
                }
            }
        }
        let mut w = WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
        assert!(w
            .invoke("absent", vec![])
            .unwrap()
            .result
            .unwrap_err()
            .to_string()
            .contains("finding Steel function absent"));
        quiet(w.eval("(set! yinz-worker-bind #f)").unwrap());
        assert!(w
            .bind_worker("task".into())
            .unwrap()
            .result
            .unwrap_err()
            .to_string()
            .contains("calling Steel function yinz-worker-bind"));
    }
}

#[test]
fn worker_callbacks_keep_deferred_attachment() {
    use crate::async_tests::geometry;
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut runtime = WorkerRuntime::historical(geometry::host(calls.clone())).unwrap();
    runtime.eval(geometry::SOURCE).unwrap().result.unwrap();
    geometry::check(calls, |name, args| {
        runtime.invoke(name, args).unwrap().result.unwrap()
    });
}

#[test]
fn describe_evaluated_hooks_and_bridge_errors() {
    let mut w = WorkerRuntime::historical(|actor, permission_id, command| {
        assert_eq!((actor, permission_id), (None, None));
        assert_eq!(command, "denied");
        anyhow::bail!("no authority")
    })
    .unwrap();
    quiet(
        w.eval(
            r#"
        (yinz-declare-pane-unless "mode" "hide")
        (define original yinz-pane-declared?)
        (define runs 0)
        (set! yinz-pane-declared? (lambda (config)
          (display "pane") (yinz-log "p") (set! runs (+ runs 1)) (original config)))
        (set! yinz-worker-names (lambda ()
          (set! runs (+ runs 1))
          (display "names") (yinz-log "n")
          (list (with-handler (lambda (e) (error-object-message e)) (yinz-declare-pane))
                (with-handler (lambda (e) (error-object-message e)) (yinz-command "denied")))))"#,
        )
        .unwrap(),
    );
    let pane = w.group().describe(json!({"mode":"hide"})).unwrap();
    assert!(!pane.result.unwrap());
    assert_eq!((pane.output, pane.logs), ("pane".into(), "p\n".into()));
    assert_eq!(quiet(w.value("runs").unwrap()), 1);
    let names = w.group().describe_names().unwrap();
    assert_eq!((names.output, names.logs), ("names".into(), "n\n".into()));
    let errors = names.result.unwrap();
    assert!(errors[0].contains("must be a top-level form"));
    assert!(errors[1].contains("no authority"));
    assert_eq!(quiet(w.value("runs").unwrap()), 2);
    for (body, cause) in [
        ("(error \"guest refusal\")", "guest refusal"),
        ("(vector 1)", "Scheme value cannot cross the JSON bridge"),
        (
            "(lambda () #t)",
            "Scheme value cannot cross the JSON bridge",
        ),
        (
            "(foldl (lambda (i v) (list v)) 1 (range 65))",
            "JSON bridge nesting exceeds 64",
        ),
        (
            "(make-bytes 99999 0)",
            "JSON bridge value exceeds size limit",
        ),
        (
            "(make-string 67108865 #\\x)",
            "JSON bridge value exceeds size limit",
        ),
    ] {
        quiet(
            w.eval(&format!(
                r#"(define (fail args) (display "out") (yinz-log "log") {body})
        (set! yinz-pane-declared? fail) (set! yinz-worker-names (lambda () (fail #f)))"#
            ))
            .unwrap(),
        );
        for outcome in [
            w.describe(json!({})).unwrap().map_result(|r| r.map(|_| ())),
            w.describe_names().unwrap().map_result(|r| r.map(|_| ())),
        ] {
            assert_eq!(outcome.output, "out");
            assert_eq!(outcome.logs, "log\n");
            let error = outcome.result.unwrap_err().to_string();
            assert!(error.contains(cause), "{error}");
        }
    }
}

fn check_description<T: serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(
    result: anyhow::Result<T>,
    legacy: serde_json::Value,
    context: &str,
) {
    match serde_json::from_value::<T>(legacy) {
        Ok(expected) => assert_eq!(result.unwrap(), expected),
        Err(cause) => {
            let error = result.unwrap_err();
            assert_eq!(error.to_string(), context);
            assert_eq!(error.chain().count(), 2);
            assert!(
                error
                    .downcast_ref::<serde_json::Error>()
                    .unwrap()
                    .to_string()
                    == cause.to_string()
            );
        },
    }
}

#[test]
fn describe_admitted_value_shapes() {
    let mut w = WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
    for body in [
        "json-null",
        "(void)",
        "#t",
        "#f",
        "-2",
        "18446744073709551615",
        "1.5",
        r#""""#,
        r#""é\n\"""#,
        "'()",
        r#"'("z" "a" "z")"#,
        r#"(immutable-vector "x" "y")"#,
        r#"(list "" #t 3)"#,
        r#"(hash "a\n" (list (hash "$yinz-bytes" "AA==")))"#,
        "(make-bytes 2 255)",
    ] {
        quiet(w.eval(&format!("(set! yinz-pane-declared? (lambda (config) {body})) (set! yinz-worker-names (lambda () {body}))")).unwrap());
        let raw = quiet(w.invoke("yinz-pane-declared?", vec![json!({})]).unwrap());
        check_description(
            w.describe(json!({})).unwrap().result,
            raw,
            "reading the Steel pane declaration",
        );
        let raw = quiet(w.invoke("yinz-worker-names", vec![]).unwrap());
        check_description(
            w.describe_names().unwrap().result,
            raw,
            "reading Steel worker names",
        );
    }
}

fn description_edge(pane: bool, list: bool, over: bool) {
    use protocol::tests::{encoded_size, legacy_size};
    let suffix = "x".repeat(if list { 2 } else { 4 } + usize::from(over));
    let text = format!(r#"(string-append (make-string 16777210 (integer->char 27)) "{suffix}")"#);
    let body = if list { format!("(list {text})") } else { text };
    let (hook, args) = if pane {
        ("yinz-pane-declared?", vec![json!({})])
    } else {
        ("yinz-worker-names", vec![])
    };
    let expected = || {
        let s = "\x1b".repeat(16_777_210) + &suffix;
        if list {
            json!([s])
        } else {
            json!(s)
        }
    };
    assert_eq!(legacy_size(&expected()), 100_663_296 + usize::from(over));
    let mut legacy = None;
    for typed in [false, true] {
        let mut w = WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap();
        let pid = w.process_id();
        quiet(w.eval(&format!(r#"(yinz-declare-pane)
            (define runs 0)
            (set! {hook} (lambda args (set! runs (+ runs 1)) (display "out") (yinz-log "log") {body}))"#)).unwrap());
        if !pane {
            if typed {
                assert!(quiet(w.group().describe(json!({})).unwrap()));
            } else {
                assert_eq!(
                    quiet(w.invoke("yinz-pane-declared?", vec![json!({})]).unwrap()),
                    true
                );
            }
        }
        w.frames = Some(vec![]);
        let outcome = if !typed {
            w.group().invoke(hook, args.clone()).unwrap()
        } else if pane {
            w.group()
                .describe(json!({}))
                .unwrap()
                .map_result(|r| r.map(Into::into))
        } else {
            w.group()
                .describe_names()
                .unwrap()
                .map_result(|r| r.map(Into::into))
        };
        assert_eq!(outcome.output, "out");
        assert_eq!(outcome.logs, "log\n");
        if over {
            frames(&mut w, &["call", "finished"]);
            let error = outcome.result.unwrap_err();
            assert_eq!(error.to_string(), LIMIT);
            assert_eq!(error.chain().count(), 1);
        } else {
            if list {
                frames(&mut w, &["call", "prefix", "reference"]);
            } else {
                frames(&mut w, &["call", "compact"]);
            }
            if !typed {
                let raw = outcome.result.unwrap();
                assert!(raw == expected());
                legacy = Some(raw);
            } else if pane {
                check_description(
                    outcome.result.map(|v| v.as_bool().unwrap()),
                    legacy.take().unwrap(),
                    "reading the Steel pane declaration",
                );
            } else if list {
                assert!(outcome.result.unwrap() == legacy.take().unwrap());
            } else {
                let error = outcome.result.unwrap_err();
                let message = error
                    .downcast_ref::<serde_json::Error>()
                    .unwrap()
                    .to_string();
                assert!(message.ends_with("expected a sequence"));
                assert!(
                    encoded_size(&protocol::LegacyReply::Finished(Arm::Err(
                        protocol::FinishedError::Message(message)
                    ))) > 96 * MIB
                );
                check_description::<Vec<String>>(
                    Err(error),
                    legacy.take().unwrap(),
                    "reading Steel worker names",
                );
            }
        }
        recovered(&mut w, pid, 1);
    }
}

#[test]
fn describe_pane_value_fit() {
    description_edge(true, false, false)
}

#[test]
fn describe_pane_value_over() {
    description_edge(true, false, true)
}

#[test]
fn describe_names_value_fit() {
    description_edge(false, true, false)
}

#[test]
fn describe_names_value_over() {
    description_edge(false, true, true)
}

#[test]
fn describe_malformed_names_error_frame() {
    description_edge(false, false, false)
}

#[test]
fn describe_malformed_names_one_over() {
    description_edge(false, false, true)
}

#[test]
fn describe_names_interruption_reaps_worker() {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut worker = WorkerRuntime::historical(move |_, _, command| {
        tx.send(command).unwrap();
        Ok(json!(true))
    })
    .unwrap();
    quiet(worker.eval(r#"(define (spin) (spin)) (set! yinz-worker-names (lambda () (yinz-command "names") (spin)))"#).unwrap());
    let pid = worker.process_id();
    let interrupt = worker.interruption_handle();
    std::thread::scope(|scope| {
        let call = scope.spawn(|| worker.describe_names());
        let marker = rx.recv_timeout(yinz_test_support::default_timeout());
        interrupt.interrupt();
        assert_eq!(marker.unwrap(), "names");
        assert!(call.join().unwrap().is_err());
    });
    assert!(worker.describe_names().is_err());
    assert_eq!(
        unsafe { libc::waitpid(pid as libc::pid_t, std::ptr::null_mut(), libc::WNOHANG) },
        -1
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ECHILD)
    );
}

#[test]
fn actor_call_stationary_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let entry = root.join("main.scm");
    let source = r#"(require "./constant.scm") answer"#;
    std::fs::write(&entry, source).unwrap();
    std::fs::write(
        root.join("constant.scm"),
        "(provide answer) (define answer 42)",
    )
    .unwrap();
    let mut w = WorkerRuntime::historical(|_, _, _| panic!("unexpected callback")).unwrap();
    let pid = w.process_id();
    assert_eq!(
        w.eval_with_source_root(source, Some(&entry), file_params(entry.clone()))
            .unwrap()
            .result
            .unwrap()
            .last()
            .unwrap(),
        "42"
    );
    assert_eq!(quiet(w.value("answer").unwrap()), 42);
    assert!(w
        .eval("(error \"ordinary failure\")")
        .unwrap()
        .result
        .is_err());
    assert_eq!(quiet(w.eval("answer").unwrap()), ["42"]);
    assert_eq!(w.process_id(), pid);
}

#[test]
fn actor_call_pre_hook_actor() {
    use super::{Actor, Entry};
    let a = Actor {
        id: 2,
        generation: Some(uuid::Uuid::from_bytes([1; 16]).to_string()),
    };
    let b = Actor {
        id: 2,
        generation: Some(uuid::Uuid::from_bytes([2; 16]).to_string()),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let mut w = WorkerRuntime::historical(move |actor, _, cmd| {
        tx.send((actor.unwrap(), cmd)).unwrap();
        Ok(json!(null))
    })
    .unwrap();
    quiet(w.acting(Entry::Enter(a.clone())).tick().unwrap());
    quiet(
        w.eval(
            r#"
        (define previous %async-actor)
        (define original yinz-async-enter)
        (define gate #f)
        (define fail #f)
        (define runs 0)
        (define (wrapper actor)
          (set! yinz-async-enter original)
          (yinz-command "before")
          (set! gate (yinz-deferred))
          (yinz-then gate (lambda (_) (yinz-command "resumed")))
          (when fail (error "before delegation"))
          (original previous))
        (define (body)
          (set! runs (+ runs 1))
          (yinz-command "body")
          (display %async-client))
        (define (resume)
          (yinz-resolve! gate #t)
          (yinz-async-poll)
          (yinz-command "after")
          (set! fail #t)
          (set! yinz-async-enter wrapper))
        (define (update event)
          (if (equal? event "InputReceived") (body) (resume))
          #f)
        (set! yinz-async-enter wrapper)"#,
        )
        .unwrap(),
    );
    let body = || json!("InputReceived");
    let out = w.acting(Entry::Enter(b.clone())).update(body()).unwrap();
    out.result.unwrap();
    assert_eq!(out.output, "2");
    assert_eq!(
        quiet(w.value("%async-actor").unwrap()),
        b.clone().into_sdk()
    );
    quiet(
        w.acting(Entry::Enter(a.clone()))
            .update(json!({"Timer": 1.0}))
            .unwrap(),
    );
    let out = w.acting(Entry::Enter(b.clone())).update(body()).unwrap();
    assert!(out.entry_failed);
    assert!(out
        .result
        .unwrap_err()
        .to_string()
        .contains("before delegation"));
    assert_eq!(quiet(w.value("runs").unwrap()), 1);
    assert_eq!(
        rx.try_iter().collect::<Vec<_>>(),
        [
            (b.clone(), json!("before")),
            (b.clone(), json!("body")),
            (b.clone(), json!("resumed")),
            (a, json!("after")),
            (b, json!("before"))
        ]
    );
}

#[test]
fn actor_call_update_then_restore() {
    use super::{Actor, Entry};
    let actor = Actor {
        id: u32::MAX,
        generation: None,
    };
    let mut w = WorkerRuntime::historical(|_, _, _| panic!()).unwrap();
    quiet(
        w.eval(
            r#"(define saved yinz-async-enter)
      (set! yinz-async-enter (lambda (a) (display "entry") (yinz-log "e") (saved a)))
      (define (update event) (display "body") (yinz-log "v") (display %async-client) #f)"#,
        )
        .unwrap(),
    );
    let mut g = w.group();
    let out = g
        .acting(Entry::Enter(actor.clone()))
        .update(json!("InputReceived"))
        .unwrap();
    assert_eq!(out.output, "entrybody4294967295");
    assert_eq!(out.logs, "e\nv\n");
    out.result.unwrap();
    quiet(g.acting(Entry::Restore(actor)).tick().unwrap());
}

#[test]
fn v1_confined_root_and_later_update() {
    for native in [false, true] {
        let mut w = if native {
            WorkerRuntime::owned_test(&binary(), |_, _, _| panic!("source callback"), |_| Ok(()))
                .unwrap()
        } else {
            WorkerRuntime::new(&binary(), |_, _, _| panic!("source callback")).unwrap()
        };
        let pid = w.process_id();
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().canonicalize().unwrap();
        let path = dir.join("main.scm");
        std::fs::write(
            dir.join("constant.scm"),
            "(provide answer) (define answer 42)",
        )
        .unwrap();
        let params = file_params(path.clone());
        use yinz_plugin_protocol::v1;
        let identity = super::Initialization {
            plugin: v1::Plugin {
                id: 1,
                location: params.location.clone(),
                generation: 1,
            },
            role: v1::Role::Parent,
            server: v1::ServerMetadata {
                binary: "yinz".into(),
                session: None,
                incarnation: None,
            },
        };
        let init = w
            .initialize(
                identity,
                r#"(require "./constant.scm") (display answer)
                (define (update event)
                  (if (equal? event "InputReceived") (error "failed") (display (+ answer 1)))
                  #f)"#,
                &path,
                params,
            )
            .unwrap();
        init.result.unwrap();
        assert_eq!(init.output, "42");
        assert!(w
            .acting(super::Entry::Enter(v1::Actor {
                id: 7,
                generation: None
            }))
            .update(json!("InputReceived"))
            .unwrap()
            .result
            .is_err());
        let update = w
            .acting(super::Entry::Enter(v1::Actor {
                id: 7,
                generation: None,
            }))
            .update(json!({"Timer": 1.0}))
            .unwrap();
        update.result.unwrap();
        assert_eq!(update.output, "43");
        assert_eq!(pid, w.process_id());
    }
}
