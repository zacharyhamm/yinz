use super::*;
use serde_json::json;

fn runtime() -> Runtime {
    Runtime::new(|_, _, command| Ok(command)).unwrap()
}

#[test]
fn render_budgets_bound_printed_returned_and_combined_output() {
    let mut runtime = runtime();
    for (printed, returned, accepted) in [
        (MAX_RENDER_BYTES, 0, true),
        (0, MAX_RENDER_BYTES, true),
        (MAX_RENDER_BYTES / 2, MAX_RENDER_BYTES / 2, true),
        (MAX_RENDER_BYTES + 1, 0, false),
        (0, MAX_RENDER_BYTES + 1, false),
        (MAX_RENDER_BYTES / 2, MAX_RENDER_BYTES / 2 + 1, false),
    ] {
        runtime.eval(&format!("(define (render rows cols) (display (make-string {printed} #\\x)) (make-string {returned} #\\y))")).unwrap();
        let frame = runtime.render(10, 80);
        assert_eq!(
            frame.is_ok(),
            accepted,
            "{printed} printed + {returned} returned"
        );
        if let Ok(frame) = frame {
            assert_eq!(frame.len(), printed + returned);
            assert!(runtime.take_output().unwrap().is_empty());
            assert_eq!(runtime.output.0.lock().unwrap().bytes.capacity(), 0);
        }
    }
}

#[test]
fn evaluation_and_diagnostics_have_independent_budgets() {
    let mut runtime = runtime();
    // String formatting includes the surrounding quotes.
    let output = runtime
        .eval(&format!("(make-string {} #\\x)", MAX_EVAL_BYTES - 2))
        .unwrap();
    assert_eq!(output.values[0].len(), MAX_EVAL_BYTES);
    for source in [
        format!("(make-string {} #\\x)", MAX_EVAL_BYTES - 1),
        format!(
            "(make-string {} #\\x) (make-string {} #\\y)",
            MAX_EVAL_BYTES / 2,
            MAX_EVAL_BYTES / 2
        ),
    ] {
        assert!(runtime.eval(&source).is_err(), "{source}");
    }
    runtime
        .eval(&format!(
            "(yinz-log (make-string {} #\\x))",
            MAX_OUTPUT_BYTES - 1
        ))
        .unwrap();
    assert_eq!(runtime.take_logs().unwrap().len(), MAX_OUTPUT_BYTES);
    assert_eq!(runtime.logs.0.lock().unwrap().bytes.capacity(), 0);
    assert!(runtime
        .eval(&format!("(yinz-log (make-string {MAX_OUTPUT_BYTES} #\\x))"))
        .is_err());
    assert!(runtime.take_output().unwrap().is_empty());
}

#[test]
fn garbage_collection_releases_discarded_native_values() {
    use std::sync::Arc;
    use steel::steel_vm::register_fn::RegisterFn;
    #[derive(Clone)]
    struct Probe {
        _owner: Arc<()>,
    }
    impl steel::rvals::Custom for Probe {}
    let count = Arc::new(());
    let factory = count.clone();
    let mut runtime = runtime();
    runtime.engine.register_fn("probe-value", move || Probe {
        _owner: factory.clone(),
    });
    runtime.eval("(define live (probe-value)) (define (probe) (define value (probe-value)) (define (read) value) (set! value (probe-value)) (vector (read)) (void))").unwrap();
    for _ in 0..1000 {
        runtime.invoke("probe", vec![]).unwrap();
    }
    // Test-only access to collection; plugins retain the existing sandbox surface.
    let mut primitives = steel::steel_vm::engine::Engine::new_raw_no_kernel();
    steel::steel_vm::primitives::register_builtin_modules(&mut primitives, true);
    let meta = primitives.builtin_modules().get("steel/meta").unwrap();
    runtime.engine.register_value(
        "probe-gc",
        meta.inner_map().get("#%gc-collect").unwrap().clone(),
    );
    runtime
        .eval(
            r#"
        (define (probe-cycles)
          (define rows (map (lambda (i) (hash "i" i "owner" (probe-value))) (range 100)))
          (define (walk i) (if (< i (length rows)) (walk (+ i 1)) (void)))
          (walk 0))
    "#,
        )
        .unwrap();
    for _ in 0..1000 {
        runtime.invoke("probe-cycles", vec![]).unwrap();
    }
    assert!(
        Arc::strong_count(&count) < 10_000,
        "unreachable recursive captures must be collected during sustained callbacks"
    );
    runtime.eval("(probe-gc)").unwrap();
    assert_eq!(
        Arc::strong_count(&count),
        3,
        "only the live value and factory may retain the payload"
    );
    runtime.eval("(set! live #f) (probe-gc)").unwrap();
    assert_eq!(
        Arc::strong_count(&count),
        2,
        "discarded payloads must be released before heap slots are reused"
    );
}

#[test]
fn list_equality_checks_shared_prefixes_with_different_tails() {
    let mut runtime = runtime();
    runtime.eval("(define prefix (range 50)) (define a (append prefix '(50))) (define b (append prefix '(51)))").unwrap();
    for expression in [
        "(equal? prefix a)",
        "(equal? a b)",
        "(equal? (list a) (list b))",
        "(eq? a b)",
    ] {
        assert_eq!(
            runtime.eval(expression).unwrap().values,
            ["#false"],
            "{expression}"
        );
    }
    assert_eq!(
        runtime.eval("(equal? a (range 51))").unwrap().values,
        ["#true"]
    );
}

#[test]
fn evaluation_persists_and_captures_output() {
    let mut runtime = runtime();
    assert_eq!(
        runtime.eval("(define answer 40)").unwrap().values,
        Vec::<String>::new()
    );
    assert_eq!(
        runtime.eval("(display \"hello\") (+ answer 2)").unwrap(),
        EvalOutput {
            output: "hello".into(),
            values: vec!["42".into()]
        }
    );
    assert!(runtime
        .eval("(display \"before\") (error \"bad\")")
        .is_err());
    assert_eq!(runtime.take_output().unwrap(), "before");
}

#[test]
fn later_repl_mutations_are_visible_to_existing_closures() {
    let mut runtime = runtime();
    runtime
        .eval("(define counter 0) (define (read-counter) counter)")
        .unwrap();
    runtime.eval("(set! counter 42)").unwrap();
    assert_eq!(runtime.eval("(read-counter)").unwrap().values, ["42"]);
}

#[test]
fn integer_immediates_preserve_values_above_the_instruction_payload_width() {
    let mut runtime = runtime();
    for value in [
        16_777_215_i64,
        16_777_216,
        2_147_483_647,
        9_007_199_254_740_991,
    ] {
        runtime.eval(&format!("(define (add x) (+ x {value})) (define (subtract x) (- x {value})) (define (compare x) (<= x {value}))")).unwrap();
        assert_eq!(
            runtime.eval("(add 1)").unwrap().values,
            [(value + 1).to_string()]
        );
        assert_eq!(
            runtime.eval("(subtract 0)").unwrap().values,
            [(-value).to_string()]
        );
        assert_eq!(
            runtime
                .eval(&format!("(list (compare {value}) (compare {}))", value + 1))
                .unwrap()
                .values,
            ["(#true #false)"]
        );
    }
}

#[test]
fn bridge_preserves_json_types_and_integer_extremes() {
    let value = json!({"null": null, "false": false, "array": [[], {}, "é"], "min": i64::MIN, "max": u64::MAX, "fraction": 1.5});
    assert_eq!(from_scheme(&to_scheme(&value).unwrap()).unwrap(), value);
    let mut runtime = runtime();
    let result = runtime
        .eval("(yinz-json-string (yinz-command (hash \"Subscribe\" '(\"Key\"))))")
        .unwrap();
    assert_eq!(result.values.len(), 1);
    assert!(result.values[0].contains("Subscribe"));
    assert!(runtime.eval("(yinz-command (hash 'key 1))").is_err());
    assert!(runtime.eval("(yinz-command 18446744073709551616)").is_err());
}

#[test]
fn host_errors_are_scheme_errors() {
    let mut runtime = Runtime::new(|_, _, _| Err(anyhow!("permission denied"))).unwrap();
    assert!(runtime
        .eval("(yinz-command \"GetPluginIds\")")
        .unwrap_err()
        .to_string()
        .contains("permission denied"));
}

#[test]
fn lifecycle_hooks_use_values_and_capture_render() {
    let mut runtime = runtime();
    runtime.load(json!({})).unwrap();
    assert!(!runtime.update(json!({})).unwrap());
    assert_eq!(runtime.render(1, 2).unwrap(), "");
    runtime.eval("(define state 0) (define (load config) (set! state (hash-ref config \"value\"))) (define (update event) (set! state (+ state event)) #t) (define (pipe msg) #f) (define (render rows cols) (display state) (display \"x\") (write cols)) (define (unload) (set! state 0))").unwrap();
    runtime.load(json!({"value": 3})).unwrap();
    assert!(runtime.update(json!(4)).unwrap());
    assert!(!runtime.pipe(Value::Null).unwrap());
    assert_eq!(runtime.render(10, 20).unwrap(), "7x20");
    runtime.unload().unwrap();
    assert_eq!(runtime.eval("state").unwrap().values, ["0"]);
}

#[test]
fn filesystem_process_network_and_engine_escape_are_unavailable() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("secret.scm");
    std::fs::write(&file, "(provide secret) (define secret 77)").unwrap();
    let mut runtime = runtime();
    for source in [
        "(open-input-file \"/etc/passwd\")".to_owned(),
        "(require-builtin steel/process)".to_owned(),
        "(require-builtin steel/meta) (Engine::new)".to_owned(),
        "(require-builtin steel/tcp)".to_owned(),
        "(Engine::new)".to_owned(),
        "(load-dylib \"bad\")".to_owned(),
        "(env-var \"HOME\")".to_owned(),
        "(eval \"(+ 1 2)\")".to_owned(),
        format!("(require {:?}) secret", file.to_str().unwrap()),
        "(stdin)".to_owned(),
        "(stdout)".to_owned(),
        "(yinz-raw-display \"escape\")".to_owned(),
        "(require-builtin steel/ports) (#%raw-display \"escape\")".to_owned(),
        "(require-builtin steel/ports) (#%read-char)".to_owned(),
        "(require-builtin steel/ports) (#%default-output-port)".to_owned(),
    ] {
        assert!(runtime.eval(&source).is_err(), "escape succeeded: {source}");
    }
}

#[test]
fn conversion_limits_reject_deep_and_large_values() {
    let mut value = Value::Null;
    for _ in 0..66 {
        value = json!([value]);
    }
    assert!(to_scheme(&value).is_err());
    assert!(to_scheme(&json!("x".repeat(bridge::MAX_INPUT_BYTES + 1))).is_err());
    assert!(from_scheme(&steel::rvals::SteelVal::StringV(
        "x".repeat(64 * 1024 * 1024 + 1).into()
    ))
    .is_err());
    let mut runtime = runtime();
    assert!(runtime.eval("(yinz-command (lambda () 1))").is_err());
}

#[test]
fn model_conversion_uses_bounded_inbound_limits_without_command_encoding() {
    use steel::rvals::{SteelByteVector, SteelVal};
    let values = to_scheme(&json!(vec![0; 100_000])).unwrap();
    assert!(from_scheme(&values).is_err());
    assert_eq!(
        bridge::from_model(&values).unwrap(),
        json!(vec![0; 100_000])
    );
    let oversized = SteelVal::ByteVector(SteelByteVector::new(vec![0; 4_194_304]));
    assert!(bridge::from_model(&oversized).is_err());
    let oversized = SteelVal::StringV("x".repeat(bridge::MAX_INPUT_BYTES + 1).into());
    assert!(bridge::from_model(&oversized).is_err());
    let mut nested = SteelVal::BoolV(false);
    for _ in 0..65 {
        nested = SteelVal::ListV(vec![nested].into());
    }
    assert!(bridge::from_model(&nested).is_err());
    let mut runtime = runtime();
    runtime
        .eval(r#"(define bytes-model (hash "Write" (string->bytes "abc")))"#)
        .unwrap();
    let value = runtime.engine.extract_value("bytes-model").unwrap();
    assert_eq!(
        bridge::from_model(&value).unwrap(),
        json!({"Write": [97, 98, 99]})
    );
    assert!(bridge::from_command(&value).unwrap()["Write"].is_object());
}

#[test]
fn repl_parser_recognizes_multiline_forms() {
    assert!(!source_complete("(+ 1"));
    assert!(!source_complete("'"));
    assert!(source_complete("(+ 1 2)"));
    assert!(source_complete(")"));
    assert!(source_complete("; comment"));
    assert!(!source_complete("\"unfinished string"));
    assert!(source_complete("\"finished string\""));
    assert!(!source_complete("#| outer #| nested |#"));
    assert!(source_complete("#| outer #| nested |# |#"));
    assert!(!source_complete("|unfinished identifier"));
}

#[test]
fn source_nesting_is_bounded_before_recursive_parsing() {
    let mut runtime = runtime();
    for source in ["(".repeat(129), "'".repeat(129)] {
        assert!(source_complete(&source));
        assert!(runtime
            .eval(&source)
            .unwrap_err()
            .to_string()
            .contains("nesting"));
    }
    assert!(runtime.eval(&format!("\"{}\"", "(".repeat(1000))).is_ok());
}

#[test]
fn comment_chains_do_not_recurse_in_the_source_guard() {
    let comments = "; comment\n".repeat(30_000);
    assert!(source_complete(&comments));
    assert_eq!(runtime().eval(&(comments + "42")).unwrap().values, ["42"]);
    assert!(validate_source(&format!("{}1", "'; comment\n".repeat(129))).is_err());
}

#[test]
fn native_plugin_helpers_preserve_text_and_validate_bytes() {
    let mut runtime = runtime();
    assert_eq!(
        runtime
            .eval(r#"(equal? (yinz-markdown-escape "**name**") "\\*\\*name\\*\\*")"#)
            .unwrap()
            .values,
        ["#true"]
    );
    assert_eq!(
        runtime
            .eval("(yinz-text-sanitize \"a\\tb\\n\\u{1b}[31mc\")")
            .unwrap()
            .values,
        ["\"a    b\\nc\""]
    );
    assert_eq!(
        runtime
            .eval("(yinz-decode-utf8 '(97 255 98))")
            .unwrap()
            .values,
        ["\"a�b\""]
    );
    assert!(runtime.eval("(yinz-decode-utf8 '(256))").is_err());
    assert!(runtime.eval("(yinz-decode-utf8 '(-1))").is_err());
    assert_eq!(
        runtime.eval("(<= 0 (yinz-now-ms))").unwrap().values,
        ["#true"]
    );
}

#[test]
fn utc_date_parts_use_explicit_timestamps_and_offsets() {
    let mut runtime = runtime();
    assert_eq!(
        runtime.invoke("yinz-utc-date", vec![json!(0)]).unwrap(),
        json!({"year":1970,"month":1,"day":1,"weekday":4,"hour":0,"minute":0,"second":0})
    );
    assert_eq!(
        runtime
            .invoke("yinz-utc-date", vec![json!(-3600000)])
            .unwrap()["hour"],
        23
    );
    assert!(
        runtime
            .invoke("yinz-wall-clock-ms", vec![])
            .unwrap()
            .as_i64()
            .unwrap()
            > 0
    );
}

#[test]
fn interruption_stops_running_bytecode() {
    use std::sync::mpsc;
    use std::time::Duration;
    let (ready, started) = mpsc::channel();
    let mut runtime = Runtime::new(move |_, _, _| {
        ready.send(()).context("signaling bytecode start")?;
        Ok(Value::Null)
    })
    .unwrap();
    let interrupted = runtime.interruption_handle();
    let worker = std::thread::spawn(move || {
        runtime.eval("(define (spin) (spin)) (yinz-command \"ready\") (spin)")
    });
    started.recv_timeout(Duration::from_secs(10)).unwrap();
    interrupted.interrupt();
    assert!(worker.join().unwrap().is_err());
}

#[test]
fn scheme_sort_and_exception_handler_support_plugin_callbacks() {
    let mut runtime = Runtime::new(|_, _, _| Err(anyhow!("permission denied"))).unwrap();
    assert_eq!(
        runtime
            .eval("(sort '(3 1 2) (lambda (a b) (< a b)))")
            .unwrap()
            .values,
        ["(1 2 3)"]
    );
    assert_eq!(runtime.eval("(with-handler (lambda (error) (error-object-message error)) (yinz-command \"GetPluginIds\"))").unwrap().values, ["\"permission denied\""]);
}

#[test]
fn checking_compiles_without_executing_host_commands_or_output() {
    let mut runtime = Runtime::new(|_, _, _| panic!("check executed a host command")).unwrap();
    runtime.check("(yinz-command \"GetPluginIds\") (display \"must not execute\") (error \"not during check\")").unwrap();
    assert!(runtime.check("(missing-command)").is_err());
    assert!(runtime.check("(define)").is_err());
    assert_eq!(runtime.take_output().unwrap(), "");
}

#[test]
fn injected_monotonic_clock_drives_the_precompiled_async_sdk() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let now = Arc::new(AtomicU64::new(0));
    let clock = now.clone();
    let mut runtime = Runtime::new_with_clock(
        |_, _, _| Ok(Value::Null),
        move || clock.load(Ordering::Relaxed),
    )
    .unwrap();
    runtime
        .eval(
            r#"
            (define text "waiting")
            (define (load configuration)
              (yinz-then (yinz-sleep 100) (lambda (ignored) (set! text "awake"))))
            (define (render rows columns) text)
            "#,
        )
        .unwrap();
    runtime.load(json!({})).unwrap();
    assert_eq!(runtime.render(1, 80).unwrap(), "waiting");
    now.store(99, Ordering::Relaxed);
    runtime.update(json!({"Timer":0})).unwrap();
    assert_eq!(runtime.render(1, 80).unwrap(), "waiting");
    now.store(100, Ordering::Relaxed);
    runtime.update(json!({"Timer":0})).unwrap();
    assert_eq!(runtime.render(1, 80).unwrap(), "awake");
    now.store(u64::MAX, Ordering::Relaxed);
    assert_eq!(
        runtime.invoke("yinz-now-ms", vec![]).unwrap(),
        json!(isize::MAX)
    );
}

#[test]
fn internal_definitions_preserve_effect_order_in_bodies_with_local_functions() {
    let mut runtime = runtime();
    runtime
        .eval(
            r#"
        (define offset 0)
        (define (compute now value)
          (define (two x) (+ x 1))
          (when (> now 0) (set! offset value))
          (define date (+ now (* offset 1000)))
          (list date (two 1)))
        (define (recursive limit)
          (define (even? n) (if (= n 0) #t (odd? (- n 1))))
          (define (odd? n) (if (= n 0) #f (even? (- n 1))))
          (define answer (even? limit))
          answer)
        "#,
        )
        .unwrap();
    assert_eq!(
        runtime.invoke("compute", vec![json!(0), json!(0)]).unwrap(),
        json!([0, 2])
    );
    assert_eq!(
        runtime
            .invoke("compute", vec![json!(3600000), json!(19800)])
            .unwrap(),
        json!([23400000, 2])
    );
    assert_eq!(
        runtime.invoke("recursive", vec![json!(24)]).unwrap(),
        json!(true)
    );
    assert_eq!(
        runtime.invoke("recursive", vec![json!(25)]).unwrap(),
        json!(false)
    );
}

#[test]
fn bridge_accepts_a_large_host_tab_inventory_within_the_ipc_budget() {
    let tabs: Vec<_> = (0..10_002)
        .map(|position| yinz_types::data::TabInfo {
            position: yinz_types::internal_ids::TabPosition::new(position),
            name: format!("tab-{position}"),
            ..Default::default()
        })
        .collect();
    let event = serde_json::json!({"TabUpdate": tabs});
    assert!(serde_json::to_vec(&event).unwrap().len() < bridge::MAX_INPUT_BYTES);
    let mut runtime = runtime();
    runtime.eval("(define tab-count 0) (define (update event) (set! tab-count (length (hash-ref event \"TabUpdate\"))) #t)").unwrap();
    assert!(runtime.update(event).unwrap());
    assert_eq!(runtime.value("tab-count").unwrap(), 10_002);
}

#[test]
fn compile_only_diagnostics_include_the_failing_source() {
    let mut runtime = Runtime::new(|_, _, _| anyhow::bail!("check must not execute")).unwrap();
    let error = runtime
        .check("(define valid 1)\n(lambda (x))")
        .unwrap_err()
        .to_string();
    assert!(error.contains("(lambda (x))"), "{error}");
}

#[test]
fn engine_free_builtin_models_match_steel() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../yinz-builtins/src/unit/fixtures/model-parity.json"
    ))
    .unwrap();
    let rows = fixture["project_rows"].clone();
    let report = fixture["apply_report"].clone();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    let mut runtime = Runtime::new(move |_, _, command| {
        let mut seen = seen.lock().unwrap();
        seen.push(command);
        match seen.len() {
            1 => Ok(rows.clone()),
            2 => Ok(report.clone()),
            _ => panic!("unexpected host command"),
        }
    })
    .unwrap();
    let mut model = |ns: &str, op: &str, args: Value| {
        runtime
            .invoke("yinz-agent-model", vec![json!(ns), json!(op), args])
            .unwrap()
    };

    assert_eq!(
        model("launch", "BuiltinOffered", json!([])),
        fixture["builtins"]
    );
    assert_eq!(model("launch", "Defaults", json!([])), fixture["defaults"]);
    for (kind, options) in fixture["builtin_options"].as_object().unwrap() {
        assert_eq!(
            model("launch", "EffortOptions", json!([kind])),
            options["efforts"]
        );
        assert_eq!(
            model("launch", "PermissionModes", json!([kind])),
            options["modes"]
        );
    }
    for snapshot in fixture["snapshots"].as_array().unwrap() {
        let mut launch = |op, args| {
            model(
                "providers",
                "WithSnapshot",
                json!([snapshot["providers"], "launch", op, args]),
            )
        };
        assert_eq!(launch("Offered", json!([])), snapshot["offered"]);
        for (alias, options) in snapshot["options"].as_object().unwrap() {
            assert_eq!(launch("EffortOptions", json!([alias])), options["efforts"]);
            assert_eq!(launch("PermissionModes", json!([alias])), options["modes"]);
        }
    }
    let request = model("store", "ProjectListRequest", Value::Null);
    assert_eq!(request, fixture["project_request"]);
    assert_eq!(
        model(
            "store",
            "OwnedRowsRequest",
            json!({
                "entity": "pane", "host_id": "host-a", "yinz_session_name": "session-a"
            })
        ),
        fixture["owned_request"]
    );

    let mut rows = runtime
        .invoke("yinz-data-fetch", vec![json!("shared:yinz"), request])
        .unwrap();
    assert_eq!(rows, fixture["project_rows"]);
    let registry = runtime
        .invoke(
            "yinz-agent-model",
            vec![json!("projects"), json!("FromRows"), json!([rows])],
        )
        .unwrap();
    assert_eq!(registry, json!({"app": fixture["project"]}));
    assert_eq!(
        runtime
            .invoke(
                "yinz-agent-model",
                vec![
                    json!("projects"),
                    json!("ForCwd"),
                    json!([registry, "/work/app/src"])
                ]
            )
            .unwrap(),
        fixture["project"]
    );
    let plan = |runtime: &mut Runtime, rows| {
        runtime
            .invoke(
                "yinz-agent-model",
                vec![
                    json!("projects"),
                    json!("PlanRemember"),
                    json!([rows, "app", null, "next-trees"]),
                ],
            )
            .unwrap()
    };
    let remember = plan(&mut runtime, rows.clone());
    assert_eq!(remember, fixture["remember"]);
    let mutations = &remember["Ok"][1];
    assert_eq!(
        runtime
            .invoke(
                "yinz-data-apply",
                vec![json!("shared:yinz"), mutations.clone()]
            )
            .unwrap(),
        fixture["apply_report"]
    );
    rows["truncated"] = json!(true);
    rows["next_cursor"] = json!(17);
    assert_eq!(plan(&mut runtime, rows), fixture["remember_incomplete"]);
    assert_eq!(
        *calls.lock().unwrap(),
        [
            fixture["project_fetch"].clone(),
            json!({"DataApply": {"namespace": "shared:yinz", "mutations": fixture["remember"]["Ok"][1]}})
        ]
    );
}

#[test]
fn agent_model_boundary_rejects_unknown_operations_and_invalid_arguments() {
    let mut runtime = Runtime::new(|_, _, _| panic!("pure models must not call the host")).unwrap();
    for (namespace, operation, args) in [
        ("unknown", "FetchLimit", json!([])),
        ("store", "unknown", json!([])),
        ("agents", "NormalizePath", json!([42])),
        ("agents", "NormalizePath", json!([])),
        ("agents", "MessageSourceExists", json!(["source", null])),
        ("agents", "MessageSourceExists", json!(["source", 42, []])),
        ("store", "OwnedBy", json!({"host_id": true})),
        ("providers", "WithSnapshot", json!([])),
    ] {
        assert!(
            runtime
                .invoke(
                    "yinz-agent-model",
                    vec![json!(namespace), json!(operation), args],
                )
                .is_err(),
            "{namespace}.{operation} accepted invalid input"
        );
    }
    assert_eq!(
        runtime
            .invoke(
                "yinz-agent-model",
                vec![json!("store"), json!("FetchLimit"), json!([])],
            )
            .unwrap(),
        json!(agent_proto::store::LIST_FETCH_LIMIT)
    );
}

#[test]
fn agent_model_recognizes_legacy_worker_sources_without_host_calls() {
    let mut runtime = Runtime::new(|_, _, _| panic!("pure models must not call the host")).unwrap();
    let entries = json!([{"revision":1, "kind":"message", "text":"answer",
        "worker_id":"worker", "event_id":"message:[\"old-turn\",\"conversation:worker:reply\"]"}]);
    for (source, worker, expected) in [
        ("claude:conversation:worker:reply", Some("worker"), true),
        ("claude:other:worker:reply", Some("worker"), false),
        ("claude:conversation:worker:reply", None, false),
    ] {
        assert_eq!(
            runtime
                .invoke(
                    "yinz-agent-model",
                    vec![
                        json!("agents"),
                        json!("MessageSourceExists"),
                        json!([source, worker, entries])
                    ]
                )
                .unwrap(),
            expected
        );
    }
}

#[test]
fn agent_models_use_explicit_provider_snapshots_without_cross_runtime_leaks() {
    use yinz_types::agent::provider::{self, AgentProvider};
    let provider = AgentProvider {
        kind: "testprovider".into(),
        executable: "testprovider".into(),
        ..Default::default()
    };
    let mut a = runtime();
    let mut b = runtime();
    a.eval(&format!(
        "(define providers (yinz-json-parse {:?}))",
        serde_json::to_string(&vec![provider.clone()]).unwrap()
    ))
    .unwrap();
    assert_eq!(a.eval("(yinz-agent-model \"providers\" \"WithSnapshot\" (list providers \"agents\" \"KindFromCommand\" (list \"testprovider --run\")))").unwrap().values, vec!["\"testprovider\""]);
    assert_eq!(
        b.eval("(yinz-agent-model \"agents\" \"KindFromCommand\" (list \"testprovider --run\"))")
            .unwrap()
            .values,
        vec!["json-null"]
    );
    assert_eq!(
        a.eval("(yinz-agent-model \"agents\" \"KindFromCommand\" (list \"testprovider --run\"))")
            .unwrap()
            .values,
        vec!["json-null"]
    );
    provider::with_snapshot(&[provider], || {
        assert!(provider::provider("testprovider").is_some());
        let _ = std::panic::catch_unwind(|| provider::with_snapshot(&[], || panic!("restore")));
        assert!(provider::provider("testprovider").is_some());
    });
}

#[test]
fn injected_wall_clock_tracks_the_same_replay_time_as_monotonic_clock() {
    let clock = Arc::new(std::sync::atomic::AtomicU64::new(1_700_000_000_000));
    let mono = clock.clone();
    let wall = clock.clone();
    let mut runtime = Runtime::new_with_clocks(
        |_, _, command| Ok(command),
        move || mono.load(std::sync::atomic::Ordering::SeqCst),
        move || wall.load(std::sync::atomic::Ordering::SeqCst) as i64,
    )
    .unwrap();
    assert_eq!(
        runtime
            .eval("(= (yinz-now-ms) (yinz-wall-clock-ms))")
            .unwrap()
            .values,
        vec!["#true"]
    );
    clock.fetch_add(1_000, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        runtime.eval("(yinz-wall-clock-ms)").unwrap().values,
        vec!["1700000001000"]
    );
}

#[test]
fn data_sdk_pages_through_host_calls_with_optional_initial_cursors() {
    for initial in [
        json!({"entity": "project"}),
        json!({"entity": "project", "after_id": null}),
        json!({"entity": "project", "after_id": 5}),
    ] {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let calls = seen.clone();
        let mut runtime = Runtime::new(move |_, _, command| {
            let mut calls = calls.lock().unwrap();
            calls.push(command);
            Ok(if calls.len() == 1 {
                json!({"columns":["id"],"rows":[[{"Int":6}]],"truncated":true,"next_cursor":6})
            } else {
                json!({"columns":["id"],"rows":[[{"Int":7}]],"truncated":false,"next_cursor":null})
            })
        })
        .unwrap();
        assert_eq!(
            runtime
                .invoke(
                    "yinz-data-fetch-all",
                    vec![json!("shared:yinz"), initial.clone()]
                )
                .unwrap(),
            json!({"columns":["id"],"rows":[[{"Int":6}],[{"Int":7}]],"truncated":false,"next_cursor":null})
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(
            seen[0]["DataFetch"]["request"].get("after_id"),
            initial.get("after_id")
        );
        assert_eq!(seen[1]["DataFetch"]["request"]["namespace"], "shared:yinz");
        assert_eq!(seen[1]["DataFetch"]["request"]["after_id"], 6);
    }
}

#[test]
fn data_sdk_rejects_missing_or_stalled_response_cursors() {
    for (cursor, expected) in [
        (None, "next_cursor"),
        (Some(json!(null)), "missing cursor"),
        (Some(json!(5)), "cursor did not advance"),
        (Some(json!(4)), "cursor did not advance"),
    ] {
        let mut page = json!({"columns":[],"rows":[],"truncated":true});
        if let Some(cursor) = cursor {
            page["next_cursor"] = cursor;
        }
        let mut runtime = Runtime::new(move |_, _, _| Ok(page.clone())).unwrap();
        let error = runtime
            .invoke(
                "yinz-data-fetch-all",
                vec![
                    json!("shared:yinz"),
                    json!({"entity":"project","after_id":5}),
                ],
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn errors_preserve_literal_strings_when_caught_and_rethrown() {
    let mut runtime = runtime();
    runtime
        .eval(
            r#"(define message "a \"quoted\" line\nwith\\path")
      (define first (with-handler (lambda (error) (error-object-message error)) (error message)))
      (define second (with-handler (lambda (error) (error-object-message error)) (error first)))"#,
        )
        .unwrap();
    assert_eq!(
        runtime.value("first").unwrap(),
        json!(" a \"quoted\" line\nwith\\path")
    );
    assert_eq!(
        runtime.value("second").unwrap(),
        json!("  a \"quoted\" line\nwith\\path")
    );
}

#[test]
fn character_classification_preserves_unicode_letters_and_numbers() {
    let mut runtime = runtime();
    assert_eq!(
        runtime
            .eval(r#"(map char-alphanumeric? (string->list "Aé日٣Ⅷ— !"))"#)
            .unwrap()
            .values,
        ["(#true #true #true #true #true #false #false #false)"]
    );
}

#[test]
fn json_encoding_sorts_object_keys_recursively_and_preserves_array_order() {
    let mut runtime = runtime();
    runtime.eval("(define encoded (yinz-json-string (hash \"z\" (list 2 1) \"a\" (hash \"b\" 1 \"a\" 2 \"é\" 3))))").unwrap();
    assert_eq!(
        runtime.value("encoded").unwrap(),
        json!(r#"{"a":{"a":2,"b":1,"é":3},"z":[2,1]}"#)
    );
}

#[test]
fn json_unicode_keys_sort_by_codepoint() {
    let mut runtime = runtime();
    runtime
        .eval(r#"(define encoded (yinz-json-string (hash "日" 1 "é" 2 "a" 3)))"#)
        .unwrap();
    assert_eq!(
        runtime.value("encoded").unwrap(),
        json!(r#"{"a":3,"é":2,"日":1}"#)
    );
}

#[test]
fn captured_mutable_locals_are_values_before_and_after_mutation() {
    let mut runtime = runtime();
    runtime
        .eval(
            r#"
      (define (capture-check)
        (define n 8)
        (define seen (vector n))
        (for-each (lambda (ignored) (vector-push! seen n)) '(1))
        (set! n 9)
        (vector-push! seen n)
        (for-each (lambda (ignored) (vector-push! seen n)) '(1))
        (map (lambda (index) (vector-ref seen index)) (range (vector-length seen))))
      (define captured-values (capture-check))
    "#,
        )
        .unwrap();
    assert_eq!(
        runtime.value("captured-values").unwrap(),
        json!([8, 8, 9, 9])
    );
}

#[test]
fn server_metadata_is_host_supplied_once_and_does_not_depend_on_guest_config() {
    let mut runtime = runtime();
    assert_eq!(
        runtime.invoke("yinz-server-session", vec![]).unwrap(),
        serde_json::Value::Null
    );
    runtime
        .set_server_metadata(crate::ServerMetadata {
            binary: "/opt/yinz/bin/yinz".into(),
            session: Some("real-session".into()),
            incarnation: Some("server-generation".into()),
        })
        .unwrap();
    runtime.eval("(define (load config) (void))").unwrap();
    runtime
        .load(json!({"session": "forged-session", "binary": "/tmp/guest"}))
        .unwrap();
    assert_eq!(
        runtime.invoke("yinz-server-binary", vec![]).unwrap(),
        json!("/opt/yinz/bin/yinz")
    );
    assert_eq!(
        runtime.invoke("yinz-server-session", vec![]).unwrap(),
        json!("real-session")
    );
    assert_eq!(
        runtime.invoke("yinz-server-incarnation", vec![]).unwrap(),
        json!("server-generation")
    );
    assert!(runtime
        .set_server_metadata(crate::ServerMetadata {
            binary: "replacement".into(),
            session: None,
            incarnation: None,
        })
        .is_err());
}

#[test]
fn explicit_mock_callbacks_preserve_lexical_state_and_reentrant_controls() {
    let stored = std::sync::Arc::new(std::sync::Mutex::new(None::<crate::JsonCallback>));
    let callbacks = stored.clone();
    let mut runtime = Runtime::new(move |_, _, value| {
        let callback = callbacks.lock().unwrap().clone().unwrap();
        callback.call(value)
    })
    .unwrap();
    let callbacks = stored.clone();
    runtime.register_mock_callbacks(move |_, callback| {
        *callbacks.lock().unwrap() = Some(callback);
        Ok(())
    });
    runtime.register_json_function("control", |value| Ok(json!({"echo":value})));
    runtime
        .eval(
            r#"
      (define count 0)
      (define observed json-null)
      (let ((local 10))
        (%yinz-register-callback "mock" (%yinz-capture-callback
          (lambda (argument)
            (set! count (+ count 1))
            (set! local (+ local 1))
            (set! observed (control argument))
            (list count local observed)))))
    "#,
        )
        .unwrap();
    runtime
        .eval(r#"(define first-reply (yinz-command "one"))"#)
        .unwrap();
    assert_eq!(
        runtime.value("first-reply").unwrap(),
        json!([1, 11, {"echo":"one"}])
    );
    runtime
        .eval(r#"(set! count 8) (yinz-command "two")"#)
        .unwrap();
    assert_eq!(runtime.value("count").unwrap(), json!(9));
    assert_eq!(runtime.value("observed").unwrap(), json!({"echo":"two"}));
}

#[test]
fn provider_snapshot_cache_tracks_replacements_and_mutable_inputs() {
    let mut runtime = runtime();
    runtime
        .eval(
            r#"
        (define providers (list (hash "kind" "testprovider" "executable" "testprovider")))
        (define (detect snapshot)
          (yinz-agent-model "providers" "WithSnapshot"
            (list snapshot "agents" "KindFromCommand" '("testprovider --run"))))
    "#,
        )
        .unwrap();
    for _ in 0..2 {
        assert_eq!(
            runtime.eval("(detect providers)").unwrap().values,
            vec!["\"testprovider\""]
        );
    }
    assert_eq!(
        runtime.eval("(detect '())").unwrap().values,
        vec!["json-null"]
    );
    assert_eq!(
        runtime.eval("(detect providers)").unwrap().values,
        vec!["\"testprovider\""]
    );
    assert!(runtime.eval("(detect (list (hash \"kind\" 42)))").is_err());
    assert!(
        runtime.eval("(detect car)").is_err(),
        "unsupported values must be rejected without a panic"
    );
    runtime
        .eval(
            r#"
        (define integers (list (hash-insert (car providers) "input" (hash "submit_delay_ms" 100))))
        (define floats (list (hash-insert (car providers) "input" (hash "submit_delay_ms" 100.0))))
        (detect integers)
    "#,
        )
        .unwrap();
    assert!(
        runtime.eval("(detect floats)").is_err(),
        "different objects must pass typed validation even when Scheme considers them equal"
    );
    runtime
        .eval(
            r#"
        (define aliases (bytes))
        (define mutable-providers (list (hash-insert (car providers) "aliases" aliases)))
    "#,
        )
        .unwrap();
    assert_eq!(
        runtime.eval("(detect mutable-providers)").unwrap().values,
        vec!["\"testprovider\""]
    );
    runtime.eval("(bytes-push! aliases 65)").unwrap();
    assert!(
        runtime.eval("(detect mutable-providers)").is_err(),
        "mutated bytevectors must be validated again"
    );
    assert_eq!(
        runtime.eval("(detect providers)").unwrap().values,
        vec!["\"testprovider\""]
    );
}

#[test]
fn pane_snapshot_cache_keeps_views_and_revalidates_changed_inputs() {
    use yinz_types::data::{PaneInfo, PaneManifest};
    let mut runtime = runtime();
    let manifest = PaneManifest {
        panes: [(
            Default::default(),
            vec![PaneInfo {
                title: "original".into(),
                ..Default::default()
            }],
        )]
        .into(),
    };
    runtime.engine.register_value(
        "manifest",
        crate::to_scheme(&serde_json::to_value(manifest).unwrap()).unwrap(),
    );
    runtime
        .eval(
            r#"
        (define tabs '())
        (define (view op value) (yinz-agent-model "agents" op (list value tabs)))
        (define original (view "TerminalPanes" manifest))
        (view "SuppressedPanes" manifest)
        (view "FocusedPane" manifest)
    "#,
        )
        .unwrap();
    assert_eq!(
        runtime
            .eval("(equal? original (view \"TerminalPanes\" manifest))")
            .unwrap()
            .values,
        ["#true"]
    );
    runtime
        .eval(
            r#"
        (define pane (car (hash-ref (hash-ref manifest "panes") "0")))
        (define (replace-pane pane) (hash "panes" (hash "0" (list pane))))
        (define updated (replace-pane (hash-insert pane "title" "updated")))
    "#,
        )
        .unwrap();
    assert_eq!(
        runtime
            .eval("(equal? original (view \"TerminalPanes\" updated))")
            .unwrap()
            .values,
        ["#false"]
    );
    assert!(runtime
        .eval("(view \"TerminalPanes\" (replace-pane (hash-insert pane \"pane_x\" 0.0)))")
        .is_err());
    assert_eq!(
        runtime
            .eval("(equal? original (view \"TerminalPanes\" manifest))")
            .unwrap()
            .values,
        ["#true"]
    );
}

#[test]
fn client_timezone_helpers_select_the_actor_and_preserve_null_and_raw_events() {
    use std::sync::{Arc, Mutex};
    let commands = Arc::new(Mutex::new(Vec::new()));
    let sent = commands.clone();
    let mut runtime = Runtime::new(move |actor, _, command| {
        let actor = json!(actor.map(|a| a.id).unwrap_or(3));
        sent.lock().unwrap().push(command.clone());
        Ok(if command == "GetPluginIds" {
            json!({"client_id":actor})
        } else if let Some(payload) = command.get("GetClientTimezone") {
            if payload.get("client_id").unwrap_or(&actor) == 9 {
                Value::Null
            } else {
                json!("Asia/Kolkata")
            }
        } else if command.get("GetLocalUtcOffset").is_some() {
            json!(19800)
        } else {
            Value::Null
        })
    })
    .unwrap();
    runtime
        .eval("(define (update event) (set! last-event event) #t) (define last-event #f)")
        .unwrap();
    assert_eq!(
        runtime.invoke("yinz-client-timezone", vec![]).unwrap(),
        json!("Asia/Kolkata")
    );
    assert_eq!(
        runtime
            .invoke("yinz-client-timezone", vec![json!(9)])
            .unwrap(),
        Value::Null
    );
    assert_eq!(
        runtime
            .invoke("yinz-client-utc-offset", vec![json!(0)])
            .unwrap(),
        json!(19800)
    );
    assert!(commands
        .lock()
        .unwrap()
        .contains(&json!({"GetLocalUtcOffset":{"epoch_ms":0,"client_id":3}})));
    runtime.invoke("yinz-async-enter", vec![json!(7)]).unwrap();
    runtime
        .invoke("yinz-client-utc-offset", vec![json!(-1)])
        .unwrap();
    assert!(commands
        .lock()
        .unwrap()
        .contains(&json!({"GetLocalUtcOffset":{"epoch_ms":-1,"client_id":7}})));
    let event = json!({"ClientTimezoneChanged":{"client_id":9,"timezone":null}});
    runtime.update(event.clone()).unwrap();
    assert_eq!(runtime.value("last-event").unwrap(), event);
}

#[test]
fn web_sdk_diagnostics_bound_messages_queue_output_and_clear_on_drain() {
    let mut runtime = runtime();
    runtime
        .eval(
            r#"
      (for-each (lambda (_) (%web-diagnostic (make-string 10000 #\日))) (range 70))
    "#,
        )
        .unwrap();
    let logs = runtime.take_logs().unwrap();
    assert_eq!(logs.matches("web handler:").count(), 64);
    assert!(logs.contains("truncated or dropped"));
    assert!(logs.len() < 64 * 16 * 1024 + 100);
    assert!(runtime.take_logs().unwrap().is_empty());
    assert!(runtime.take_output().unwrap().is_empty());

    runtime
        .eval(&format!(
            r#"(yinz-log (make-string {} #\x)) (%web-diagnostic "private fallback")"#,
            MAX_OUTPUT_BYTES - 1
        ))
        .unwrap();
    let logs = runtime.take_logs().unwrap();
    assert!(logs.len() <= MAX_OUTPUT_BYTES);
    assert!(logs.ends_with("[web diagnostics truncated or dropped]\n"));
    assert!(runtime.take_logs().unwrap().is_empty());
    // Saturation is secondary: subsequent evaluation and logging stay usable.
    runtime
        .eval(r#"(%web-diagnostic "plain rejection")"#)
        .unwrap();
    let logs = runtime.take_logs().unwrap();
    assert!(logs.contains("plain rejection"));
    assert!(!logs.contains("private fallback"));
    assert!(!logs.contains(".scm:"));
}

#[test]
fn web_sdk_diagnostics_clip_large_errors_after_preserving_the_failing_location() {
    let mut runtime = runtime();
    let source = format!(
        r#"(define (huge-failure) (error "{}"))
(yinz-web-route "GET" "/" (lambda (_) (huge-failure)))"#,
        "日".repeat(20_000)
    );
    runtime
        .eval_with_path(
            &source,
            Some(std::path::Path::new("/virtual/huge-error.scm")),
        )
        .unwrap();
    runtime.web(json!({"id":1,"method":"GET","path":"/","segments":[],"deadline_ms":9_000_000_000_000u64})).unwrap();
    let logs = runtime.take_logs().unwrap();
    assert!(logs.contains("huge-error.scm:1"), "{logs}");
    assert!(logs.contains("truncated or dropped"));
    assert!(logs.len() <= 16 * 1024);
    assert!(runtime.take_logs().unwrap().is_empty());
}

#[test]
fn worker_port_charge_survives_capture_and_refused_writes() {
    let mut port = Output::new(5, "too much");
    let mut clone = port.clone();
    port.write_all("界".as_bytes()).unwrap();
    assert_eq!(port.take(true).unwrap(), "界");
    assert_eq!(clone.write_all(b"abc").unwrap_err().to_string(), "too much");
    clone.write_all(b"ab").unwrap();
    assert!(port.write_all(b"\n").is_err());
    assert_eq!(port.take(true).unwrap(), "ab");
    assert!(clone.write_all(b"c").is_err());
    clone.reset_charge().unwrap();
    clone.write_all(b"12345").unwrap();
    assert_eq!(Runtime::drain_output(&port).unwrap(), "12345");
    assert_eq!(port.0.lock().unwrap().bytes.capacity(), 0);
    port.write_all(b"abcde").unwrap();
}

#[test]
fn worker_port_web_queue_matches_a_single_local_drain() {
    let mut local = runtime();
    let mut grouped = runtime();
    let mut raw = String::new();
    let mut suffix = String::new();
    for source in [
        r#"(yinz-log "one") (%web-diagnostic "first")"#,
        r#"(yinz-log "two")"#,
        r#"(for-each (lambda (_) (%web-diagnostic "later")) (range 64))"#,
    ] {
        local.eval(source).unwrap();
        grouped.eval(source).unwrap();
        raw.push_str(&grouped.logs.take(true).unwrap());
        let total = grouped.logs.0.lock().unwrap().prior;
        let (keep, update) = grouped.web_diagnostics.lock().unwrap().fragment(
            total,
            |e| grouped.diagnostic(e),
            MAX_OUTPUT_BYTES,
        );
        raw.truncate(raw.floor_char_boundary(keep));
        if let Some(update) = update {
            suffix = update;
        } else {
            assert!(source.contains("two"));
        }
    }
    assert!(raw + &suffix == local.take_logs().unwrap());
    assert!(local.take_logs().unwrap().is_empty());
}

#[test]
fn worker_port_clips_raw_utf8_before_web_markers() {
    let mut runtime = runtime();
    runtime.eval(r#"(%web-diagnostic "delayed")"#).unwrap();
    let marker = "\n[web diagnostics truncated or dropped]\n";
    let text = "界".repeat(30);
    let logs = runtime
        .web_diagnostics
        .lock()
        .unwrap()
        .drain(text, |e| runtime.diagnostic(e), 100);
    // The 20-byte remaining budget ends partway through the seventh character.
    assert_eq!(logs, format!("{}{marker}{marker}", "界".repeat(6)));
}
