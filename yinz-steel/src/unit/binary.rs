use crate::{binary, Runtime};
use serde_json::{json, Value};

#[test]
fn typed_binary_values_preserve_bytes_without_reinterpreting_json_objects() {
    let bytes = vec![0, 255, 128, 195, 40, 10, 0];
    let encoded = binary::encode(&bytes).unwrap();
    let expected = encoded.clone();
    let mut runtime = Runtime::new(move |_, _, command| {
        if command.get("FsRead").is_some() {
            Ok(encoded.clone())
        } else {
            Ok(command)
        }
    })
    .unwrap();
    runtime
        .eval("(define data (yinz-command (hash \"FsRead\" (hash))))")
        .unwrap();
    assert_eq!(
        runtime
            .eval("(list (bytevector? data) (bytes-length data) (bytes-ref data 1))")
            .unwrap()
            .values,
        ["(#true 7 255)"]
    );
    assert_eq!(runtime.value("data").unwrap(), json!(bytes));
    assert_eq!(
        runtime.eval("(yinz-decode-utf8 data)").unwrap().values[0],
        format!("{:?}", String::from_utf8_lossy(&bytes))
    );
    runtime.eval("(define (echo value) value)").unwrap();
    assert_eq!(
        runtime.invoke("echo", vec![expected.clone()]).unwrap(),
        expected
    );
    assert_eq!(
        runtime.invoke("echo", vec![json!([0, 1, 255])]).unwrap(),
        json!([0, 1, 255])
    );
    runtime
        .eval("(define seen #f) (define (update event) (set! seen event) #t)")
        .unwrap();
    runtime.update(json!({"WebRequestResult": [200, {"literal":"$yinz-bytes"}, binary::encode(&[]).unwrap(), {}]})).unwrap();
    assert_eq!(runtime.eval("(list (bytevector? (list-ref (hash-ref seen \"WebRequestResult\") 2)) (bytes-length (list-ref (hash-ref seen \"WebRequestResult\") 2)))").unwrap().values, ["(#true 0)"]);
}

#[test]
fn compact_commands_and_eight_mib_text_keep_their_supported_sizes() {
    let mut runtime = Runtime::new(|_, _, command| {
        if let Some(write) = command.get("FsWrite") {
            let bytes = binary::decode(&write["contents"])?;
            assert_eq!(bytes.len(), 8 * 1024 * 1024);
            assert_eq!(bytes.first(), Some(&255));
            assert_eq!(bytes.last(), Some(&255));
            Ok(json!(bytes.len()))
        } else {
            assert_eq!(
                command["MessageToPlugin"]["payload"]
                    .as_str()
                    .unwrap()
                    .len(),
                8 * 1024 * 1024
            );
            Ok(Value::Null)
        }
    })
    .unwrap();
    runtime
        .eval("(define data (make-bytes 8388608 255)) (yinz-trace #t)")
        .unwrap();
    assert_eq!(runtime.eval("(yinz-command (hash \"FsWrite\" (hash \"path\" \"/host/copy\" \"contents\" data)))").unwrap().values, ["8388608"]);
    // Ordinary JSON text is not constrained by the source-file or rendering budgets.
    runtime.eval("(define text (make-string 8388608 #\\x)) (define encoded (yinz-json-string text)) (define decoded (yinz-json-parse encoded))").unwrap();
    assert_eq!(
        runtime.eval("(string-length decoded)").unwrap().values,
        ["8388608"]
    );
    runtime
        .eval("(yinz-command (hash \"MessageToPlugin\" (hash \"payload\" decoded)))")
        .unwrap();
}

#[test]
fn invalid_compact_payloads_are_rejected_only_at_binary_positions() {
    assert!(binary::decode(&json!({"$yinz-bytes":"%%%"})).is_err());
    assert!(binary::decode(&json!({"$yinz-bytes":"AA==", "extra": true})).is_err());
    assert!(binary::decode(&json!([256])).is_err());
    let marker = json!({"$yinz-bytes":"%%%"});
    assert_eq!(
        crate::from_scheme(&crate::to_scheme(&marker).unwrap()).unwrap(),
        marker
    );
    let mut runtime = Runtime::new(|_, _, _| Ok(json!({"$yinz-bytes":"%%%"}))).unwrap();
    assert!(runtime
        .eval("(yinz-command (hash \"FsRead\" (hash)))")
        .is_err());
    assert_eq!(runtime.eval("(+ 1 2)").unwrap().values, ["3"]);
}

#[test]
fn legacy_project_parser_borrows_large_bytevector_without_integer_list_expansion() {
    let mut runtime = Runtime::new(|_, _, _| Ok(Value::Null)).unwrap();
    runtime.eval(r#"(define input (bytes-append (string->bytes "{\"agent\":{\"name\":\"agent\",\"root\":\"/work/agent\"}}") (make-bytes 200000 32)))
      (define registry (yinz-agent-model "projects" "ParseLegacy" (list input)))"#).unwrap();
    assert_eq!(
        runtime.value("registry").unwrap()["agent"]["root"],
        "/work/agent"
    );
}

#[test]
fn large_data_blobs_use_only_typed_data_positions_and_leave_text_json_unchanged() {
    use yinz_types::{
        data::PluginCommand,
        plugin_data::{DataValue, Mutation},
    };
    let size = 8 * 1024 * 1024;
    let blob = binary::encode(&vec![255; size]).unwrap();
    let rows = json!({"columns":["blob","text"], "rows":[[{"Blob":blob},{"Text":"{\"$yinz-bytes\":\"AA==\"}"}]], "truncated":false,"next_cursor":null});
    let watch_rows = rows.clone();
    let mut runtime = Runtime::new(move |_, _, command| {
        if command.get("DataFetch").is_some() {
            return Ok(rows.clone());
        }
        let PluginCommand::DataApply { mutations, .. } = binary::decode_command(command)? else {
            panic!("unexpected command");
        };
        let Mutation::Put { values, .. } = &mutations[0] else {
            panic!("unexpected mutation");
        };
        let DataValue::Blob(bytes) = &values[0].1 else {
            panic!("unexpected value");
        };
        assert_eq!(bytes.len(), size);
        assert!(bytes.iter().all(|byte| *byte == 255));
        Ok(Value::Null)
    })
    .unwrap();
    runtime.eval(r#"(define fetched (yinz-command (hash "DataFetch" (hash "request" (hash)))))
        (define row (car (hash-ref fetched "rows")))
        (define data (hash-ref (car row) "Blob"))
        (define text (hash-ref (cadr row) "Text"))
        (yinz-command (hash "DataApply" (hash "namespace" json-null "mutations"
          (list (hash "Put" (hash "entity" "blobs" "uid" "one" "values" (list (list "body" (hash "Blob" data))) "expect_rev" json-null))))))"#).unwrap();
    assert_eq!(
        runtime.eval("(bytes-length data)").unwrap().values,
        ["8388608"]
    );
    assert_eq!(
        runtime.value("text").unwrap(),
        json!("{\"$yinz-bytes\":\"AA==\"}")
    );
    runtime.eval("(define changed-size 0) (define (update event) (set! changed-size (bytes-length (hash-ref (car (car (hash-ref (hash-ref (hash-ref event \"PluginDataChanged\") \"rows\") \"rows\"))) \"Blob\"))) #t)").unwrap();
    runtime
        .update(json!({"PluginDataChanged":{"watch_id":1,"rows":watch_rows,"truncated":false}}))
        .unwrap();
    assert_eq!(runtime.value("changed-size").unwrap(), json!(size));
}

#[test]
fn recorded_commands_expand_only_typed_bytes_without_reordering_other_fields() {
    let subscribe = json!({"Subscribe": ["WebRequestResult", "Key", "Timer"]});
    assert_eq!(
        binary::expand_command_bytes(subscribe.clone()).unwrap(),
        subscribe
    );
    let user = json!({"MessageToPlugin": {"payload": {"$yinz-bytes":"AA=="}}});
    assert_eq!(binary::expand_command_bytes(user.clone()).unwrap(), user);
    assert_eq!(
        binary::expand_command_bytes(
            json!({"FsWrite": {"contents":binary::encode(&[0, 255]).unwrap(),"path":"/host/a"}})
        )
        .unwrap(),
        json!({"FsWrite":{"contents":[0,255],"path":"/host/a"}})
    );
}

#[test]
fn worker_event_dispatch_uses_the_same_typed_binary_boundary() {
    let mut runtime = Runtime::new(|_, _, _| Ok(Value::Null)).unwrap();
    runtime
        .eval(
            r#"(define received #f)
        (yinz-register-worker-events (lambda (event)
            (set! received (list-ref (hash-ref event "WebRequestResult") 2)) #t))"#,
        )
        .unwrap();
    runtime
        .invoke(
            "yinz-worker-event",
            vec![json!({"WebRequestResult":[200,{},binary::encode(&[0, 128, 255]).unwrap(),{}]})],
        )
        .unwrap();
    assert_eq!(
        runtime
            .eval("(list (bytevector? received) (bytes-length received) (bytes-ref received 2))")
            .unwrap()
            .values,
        ["(#true 3 255)"]
    );
}

#[test]
fn scoped_agent_models_borrow_large_binary_inputs_without_expanding_integer_lists() {
    let mut runtime = Runtime::new(|_, _, _| Ok(Value::Null)).unwrap();
    runtime.eval(r#"
        (define (model name . args) (yinz-agent-model "providers" "WithSnapshot" (list '() "agents" name args)))
        (define padding (make-bytes 200000 32))
        (define summary (bytes-append (string->bytes "{\"choices\":[{\"message\":{\"content\":\"{\\\"summary\\\":\\\"Tests pass.\\\",\\\"awaiting\\\":false}\"}}]}") padding))
        (define completion (bytes-append (string->bytes "{\"choices\":[{\"message\":{\"content\":\"Done.\"}}]}") padding))
        (define parsed-summary (model "ParseSummary" summary 7))
        (define parsed-completion (model "CompletionParse" 200 completion "request"))
        (define metadata (bytes-append (string->bytes "/work/tree\n/work/tree/.git\n/work/tree/.git\nmain\n") (make-bytes 200000 10)))
        (define parsed-git (model "GitProbe" 0 metadata (make-bytes 200000 0)))
    "#).unwrap();
    assert_eq!(
        runtime.value("parsed-summary").unwrap()["text"],
        "Tests pass."
    );
    assert_eq!(
        runtime.value("parsed-completion").unwrap()["content"],
        "Done."
    );
    assert!(runtime.value("parsed-git").unwrap()["Checkout"].is_object());
}

#[test]
fn remote_git_probe_replies_keep_large_bytes_compact_until_native_parsing() {
    let mut metadata = b"/work/tree\n/work/tree/.git\n/work/tree/.git\nmain\n".to_vec();
    metadata.extend(vec![b'\n'; 200000]);
    let reply = json!({"host":"ssh.example", "cwd":"/work/tree", "exit_code":0,
        "metadata":binary::encode(&metadata).unwrap(), "config":binary::encode(&vec![0; 200000]).unwrap()});
    let mut runtime = Runtime::new(move |_, _, _| Ok(reply.clone())).unwrap();
    runtime.eval(r#"(define probe (yinz-command (hash "GetPaneGitProbe" (hash))))
        (define result (yinz-agent-model "providers" "WithSnapshot" (list '() "agents" "GitProbe"
          (list (hash-ref probe "exit_code") (hash-ref probe "metadata") (hash-ref probe "config")))))"#).unwrap();
    assert_eq!(
        runtime
            .eval("(bytevector? (hash-ref probe \"metadata\"))")
            .unwrap()
            .values,
        ["#true"]
    );
    assert!(runtime.value("result").unwrap()["Checkout"].is_object());
}

type Call = (Option<crate::worker::Actor>, Option<String>, Value);
type Commands = std::sync::Arc<std::sync::Mutex<Vec<Call>>>;

fn recording_runtime() -> (Runtime, Commands) {
    let commands = Commands::default();
    let captured = commands.clone();
    let runtime = Runtime::new(move |actor, permission_id, command| {
        captured
            .lock()
            .unwrap()
            .push((actor, permission_id, command));
        Ok(Value::Null)
    })
    .unwrap();
    (runtime, commands)
}

fn take_command(commands: &Commands) -> Value {
    take_call(commands).2
}

fn take_call(commands: &Commands) -> Call {
    let mut commands = commands.lock().unwrap();
    assert_eq!(commands.len(), 1);
    commands.pop().unwrap()
}

fn assert_bridge_rejection(runtime: &mut Runtime, commands: &Commands, source: &str, cause: &str) {
    let error = runtime
        .eval(source)
        .expect_err("bridge should reject command");
    assert!(format!("{error:#}").contains(cause), "{error:#}");
    assert!(commands.lock().unwrap().is_empty());
}

fn assert_array_fill(field: &Value, len: usize, byte: u8) {
    let array = field.as_array().expect("expected raw numeric array");
    assert_eq!(array.len(), len);
    assert!(array
        .iter()
        .all(|value| value.as_u64() == Some(u64::from(byte))));
}

fn assert_marker_fill(field: &Value, len: usize, byte: u8) {
    assert!(
        field.get("$yinz-bytes").is_some(),
        "expected raw compact marker"
    );
    let bytes = binary::decode(field).unwrap();
    assert_eq!(bytes.len(), len);
    assert!(bytes.iter().all(|actual| *actual == byte));
}

#[test]
fn data_define_entity_blob_default_is_compact_in_actor_callback() {
    let (mut runtime, commands) = recording_runtime();
    let generation = "e28a2613-873e-4ec0-97c9-03904a897cf0";
    runtime
        .eval(&format!(
            r#"
        (yinz-async-enter (hash "id" 9 "generation" "{generation}"))
        (define default (hash "Blob" (bytes 0 128 255)))
        (define named (hash "name" "body" "kind" "Blob" "indexed" #t "full_text" #f
                            "unique" #f "required" #t "default" default))
        (define positional (list "body" "Blob" #t #f #f #t default))
        (define (send def)
          (yinz-command (hash "DataDefineEntity"
            (hash "namespace" "shared:demo" "def" def "allow_destructive" #f))))
    "#
        ))
        .unwrap();
    let mut expected = None;
    for (def, positional_def, positional_attr) in [
        (
            r#"(hash "name" "blobs" "version" 7 "attrs" (list named))"#,
            false,
            false,
        ),
        (r#"(list "blobs" 7 (list named))"#, true, false),
        (
            r#"(hash "name" "blobs" "version" 7 "attrs" (list positional))"#,
            false,
            true,
        ),
        (r#"(list "blobs" 7 (list positional))"#, true, true),
    ] {
        runtime.eval(&format!("(send {def})")).unwrap();
        let (actor, permission_id, command) = take_call(&commands);
        let actor = actor.unwrap();
        assert_eq!(actor.id, 9);
        assert_eq!(actor.generation.as_deref(), Some(generation));
        assert_eq!(permission_id, None);
        let payload = &command["DataDefineEntity"];
        assert_eq!(payload["namespace"], "shared:demo");
        assert_eq!(payload["allow_destructive"], false);
        let def = &payload["def"];
        let attrs = if positional_def {
            assert_eq!(def[0], "blobs");
            assert_eq!(def[1], 7);
            &def[2]
        } else {
            assert_eq!(def["name"], "blobs");
            assert_eq!(def["version"], 7);
            &def["attrs"]
        };
        let attr = &attrs[0];
        let default = if positional_attr {
            assert_eq!(attr[0], "body");
            assert_eq!(attr[1], "Blob");
            assert_eq!(attr[2], true);
            assert_eq!(attr[3], false);
            assert_eq!(attr[4], false);
            assert_eq!(attr[5], true);
            &attr[6]
        } else {
            assert_eq!(attr["name"], "body");
            assert_eq!(attr["kind"], "Blob");
            assert_eq!(attr["indexed"], true);
            assert_eq!(attr["full_text"], false);
            assert_eq!(attr["unique"], false);
            assert_eq!(attr["required"], true);
            &attr["default"]
        };
        let bytes = if positional_def || positional_attr {
            json!([0, 128, 255])
        } else {
            json!({"$yinz-bytes":"AID/"})
        };
        assert_eq!(default["Blob"], bytes);
        let typed = binary::decode_command(command).unwrap();
        if let Some(expected) = &expected {
            assert_eq!(&typed, expected);
        } else {
            let yinz_types::data::PluginCommand::DataDefineEntity { def, .. } = &typed else {
                panic!("expected DataDefineEntity");
            };
            assert_eq!(
                def.attrs[0].default,
                Some(yinz_types::plugin_data::DataValue::Blob(vec![0, 128, 255]))
            );
            expected = Some(typed);
        }
    }
}

#[test]
fn positional_data_request_blobs_keep_numeric_wire() {
    let (mut runtime, commands) = recording_runtime();
    runtime
        .eval(
            r#"
        (define pred (hash "Eq" (list "body" (hash "Blob" (bytes 0 128 255)))))
        (define named (hash "namespace" "shared:demo" "entity" "blobs" "filter" pred
            "search" "term" "sort" (list (list "body" "Desc")) "select" (list "body")
            "limit" 19 "offset" 2 "after_id" 8))
        (define positional (list "shared:demo" "blobs" pred "term"
            (list (list "body" "Desc")) (list "body") 19 2 8))
    "#,
        )
        .unwrap();
    for tag in ["DataFetch", "DataCount", "DataWatch"] {
        let extra = if tag == "DataWatch" {
            r#" "mode" "Ids""#
        } else {
            ""
        };
        let mut expected = None;
        for form in ["named", "positional"] {
            runtime
                .eval(&format!(
                    r#"(yinz-command (hash "{tag}" (hash "request" {form}{extra})))"#
                ))
                .unwrap();
            let wire = take_command(&commands);
            let blob = if form == "named" {
                json!({"$yinz-bytes":"AID/"})
            } else {
                json!([0, 128, 255])
            };
            let pred = json!({"Eq":["body",{"Blob":blob}]});
            let request = if form == "named" {
                json!({"namespace":"shared:demo","entity":"blobs","filter":pred,"search":"term",
                    "sort":[["body","Desc"]],"select":["body"],"limit":19,"offset":2,"after_id":8})
            } else {
                json!([
                    "shared:demo",
                    "blobs",
                    pred,
                    "term",
                    [["body", "Desc"]],
                    ["body"],
                    19,
                    2,
                    8
                ])
            };
            let payload = if tag == "DataWatch" {
                json!({"request":request,"mode":"Ids"})
            } else {
                json!({"request":request})
            };
            assert_eq!(wire, json!({tag:payload}));
            let typed = binary::decode_command(wire).unwrap();
            if let Some(expected) = &expected {
                assert_eq!(&typed, expected);
            } else {
                use yinz_types::{
                    data::PluginCommand,
                    plugin_data::{DataValue, Pred, WatchMode},
                };
                let request = match &typed {
                    PluginCommand::DataFetch { request }
                    | PluginCommand::DataCount { request }
                    | PluginCommand::DataWatch {
                        request,
                        mode: WatchMode::Ids,
                    } => request,
                    _ => panic!("expected data request"),
                };
                assert_eq!(
                    request.filter,
                    Some(Pred::Eq("body".into(), DataValue::Blob(vec![0, 128, 255])))
                );
                expected = Some(typed);
            }
        }
    }
}

#[test]
fn data_apply_update_root_comparisons_keep_legacy_wire() {
    use yinz_types::{
        data::PluginCommand,
        plugin_data::{DataValue, Mutation, Pred},
    };

    let (mut runtime, commands) = recording_runtime();
    runtime
        .eval(
            r#"
        (define (update pred)
          (hash "Update" (hash "entity" "blobs" "filter" pred "values" '() "expect_rev" json-null)))
        (define (send mutations)
          (yinz-command (hash "DataApply" (hash "namespace" json-null "mutations" mutations))))
        (define (eq-blob payload) (hash "Eq" (list "body" (hash "Blob" payload))))
        (send (list (update (eq-blob (bytes 0 128 255)))
                    (update (hash "Not" (eq-blob (bytes 255 128 0))))))
    "#,
        )
        .unwrap();
    let wire = take_command(&commands);
    assert_eq!(
        wire,
        json!({"DataApply":{"namespace":null,"mutations":[
            {"Update":{"entity":"blobs","filter":{"Eq":["body",{"Blob":[0,128,255]}]},"values":[],"expect_rev":null}},
            {"Update":{"entity":"blobs","filter":{"Not":{"Eq":["body",{"Blob":{"$yinz-bytes":"/4AA"}}]}},"values":[],"expect_rev":null}}
        ]}})
    );
    let typed_update = |filter| Mutation::Update {
        entity: "blobs".into(),
        filter,
        values: vec![],
        expect_rev: None,
    };
    assert_eq!(
        binary::decode_command(wire).unwrap(),
        PluginCommand::DataApply {
            namespace: None,
            mutations: vec![
                typed_update(Pred::Eq("body".into(), DataValue::Blob(vec![0, 128, 255]))),
                typed_update(Pred::Not(Box::new(Pred::Eq(
                    "body".into(),
                    DataValue::Blob(vec![255, 128, 0])
                )))),
            ],
        }
    );

    let update = |length, wrap| {
        let pred = format!("(eq-blob (make-bytes {length} 197))");
        let pred = if wrap {
            format!("(hash \"Not\" {pred})")
        } else {
            pred
        };
        format!("(send (list (update {pred})))")
    };
    let prefix = "/DataApply/mutations/0/Update";
    runtime.eval(&update(4_194_277, false)).unwrap();
    let mut wire = take_command(&commands);
    let field = wire
        .pointer_mut(&format!("{prefix}/filter/Eq/1/Blob"))
        .unwrap();
    assert_array_fill(field, 4_194_277, 197);
    *field = Value::Null;
    assert_eq!(
        wire,
        json!({"DataApply":{"namespace":null,"mutations":[
            {"Update":{"entity":"blobs","filter":{"Eq":["body",{"Blob":null}]},"values":[],"expect_rev":null}}
        ]}})
    );
    for size in [4_194_278, 4_194_305] {
        assert_bridge_rejection(
            &mut runtime,
            &commands,
            &update(size, false),
            "JSON bridge value exceeds size limit",
        );
    }
    runtime.eval(&update(4_194_305, true)).unwrap();
    let wire = take_command(&commands);
    assert_marker_fill(
        wire.pointer(&format!("{prefix}/filter/Not/Eq/1/Blob"))
            .unwrap(),
        4_194_305,
        197,
    );
}

#[test]
fn positional_data_blobs_keep_their_item_charge() {
    let (mut runtime, commands) = recording_runtime();
    runtime
        .eval(
            r#"
        (define (blob size) (hash "Blob" (make-bytes size 203)))
        (define (fetch size named)
          (define pred (hash "Eq" (list "body" (blob size))))
          (yinz-command (hash "DataFetch" (hash "request"
            (if named
                (hash "namespace" json-null "entity" "blobs" "filter" pred "search" json-null
                      "sort" '() "select" '() "limit" 1 "offset" 0 "after_id" json-null)
                (list json-null "blobs" pred json-null '() '() 1 0 json-null))))))
        (define (define-entity size named)
          (define def
            (if named
                (hash "name" "blobs" "version" 1 "attrs"
                    (list (hash "name" "body" "kind" "Blob" "indexed" #f "full_text" #f
                                "unique" #f "required" #f "default" (blob size))))
                (list "blobs" 1 (list (list "body" "Blob" #f #f #f #f (blob size))))))
          (yinz-command (hash "DataDefineEntity"
            (hash "namespace" json-null "allow_destructive" #f "def" def))))
    "#,
        )
        .unwrap();
    for (name, limit, positional, named, expected) in [
        (
            "fetch",
            4_194_281,
            "/DataFetch/request/2/Eq/1/Blob",
            "/DataFetch/request/filter/Eq/1/Blob",
            json!({"DataFetch":{"request":[null,"blobs",{"Eq":["body",{"Blob":null}]},null,[],[],1,0,null]}}),
        ),
        (
            "define-entity",
            4_194_278,
            "/DataDefineEntity/def/2/0/6/Blob",
            "/DataDefineEntity/def/attrs/0/default/Blob",
            json!({"DataDefineEntity":{"namespace":null,"allow_destructive":false,
                "def":["blobs",1,[["body","Blob",false,false,false,false,{"Blob":null}]]]}}),
        ),
    ] {
        runtime.eval(&format!("({name} {limit} #f)")).unwrap();
        let mut wire = take_command(&commands);
        let field = wire.pointer_mut(positional).unwrap();
        assert_array_fill(field, limit, 203);
        *field = Value::Null;
        assert_eq!(wire, expected);
        let over = limit + 1;
        assert_bridge_rejection(
            &mut runtime,
            &commands,
            &format!("({name} {over} #f)"),
            "JSON bridge value exceeds size limit",
        );
        runtime.eval(&format!("({name} {over} #t)")).unwrap();
        let compact = take_command(&commands);
        assert_marker_fill(compact.pointer(named).unwrap(), over, 203);
    }
}

#[test]
fn nested_action_bytevector_keeps_command_container_wire() {
    use yinz_types::{data::PluginCommand, input::actions::Action};

    let (mut runtime, commands) = recording_runtime();
    runtime.eval(r#"
        (define (action input)
          (hash "SkipConfirm" (hash "action"
            (hash "SkipConfirm" (hash "action" (hash "SearchInput" (hash "input" input)))))))
        (define wrapped (action (bytes 0 128 255)))
        (define (named)
          (hash "id" 23 "label" "named" "shortcut" "N" "actions" (list wrapped)
                "context" (hash "item" "named") "disabled" #t "separator" #f))
        (define (menu action)
          (yinz-command (hash "SetContextMenu" (hash "request_id" 13 "items"
            (list (named) (list 24 "positional" "P" (list action) (hash "item" "positional") #f #t))))))
    "#).unwrap();
    let expected = Action::SkipConfirm {
        action: Box::new(Action::SkipConfirm {
            action: Box::new(Action::SearchInput {
                input: vec![0, 128, 255],
            }),
        }),
    };
    let wire_action = |input: Value| {
        json!({"SkipConfirm":{"action":{
            "SkipConfirm":{"action":{"SearchInput":{"input":input}}}
        }}})
    };
    runtime
        .eval(r#"(yinz-command (hash "RunAction" (list wrapped (hash "trace" "run"))))"#)
        .unwrap();
    let run = take_command(&commands);
    assert_eq!(
        run,
        json!({"RunAction":[wire_action(json!({"$yinz-bytes":"AID/"})),{"trace":"run"}]})
    );
    assert_eq!(
        binary::decode_command(run).unwrap(),
        PluginCommand::RunAction(expected.clone(), [("trace".into(), "run".into())].into())
    );

    runtime
        .eval(
            r#"(yinz-command (hash "RebindKeys" (hash
        "keys_to_rebind" (list (list "Normal" (list (hash "Char" "k") (list "Alt")) (list wrapped)))
        "keys_to_unbind" '() "write_config_to_disk" #f)))"#,
        )
        .unwrap();
    let rebind = take_command(&commands);
    assert_eq!(
        rebind,
        json!({"RebindKeys":{"keys_to_rebind":[["Normal",[{"Char":"k"},["Alt"]],
        [wire_action(json!([0,128,255]))]]],"keys_to_unbind":[],"write_config_to_disk":false}})
    );
    let PluginCommand::RebindKeys { keys_to_rebind, .. } = binary::decode_command(rebind).unwrap()
    else {
        panic!("expected RebindKeys");
    };
    assert_eq!(
        keys_to_rebind[0].2.as_slice(),
        std::slice::from_ref(&expected)
    );

    runtime.eval("(menu wrapped)").unwrap();
    let menu = take_command(&commands);
    assert_eq!(
        menu,
        json!({"SetContextMenu":{"request_id":13,"items":[
            {"id":23,"label":"named","shortcut":"N","actions":[wire_action(json!([0,128,255]))],
             "context":{"item":"named"},"disabled":true,"separator":false},
            [24,"positional","P",[wire_action(json!([0,128,255]))],{"item":"positional"},false,true]
        ]}})
    );
    let PluginCommand::SetContextMenu { request_id, items } =
        binary::decode_command(menu.clone()).unwrap()
    else {
        panic!("expected SetContextMenu");
    };
    assert_eq!(request_id.get(), 13);
    for (item, id, label, shortcut, disabled) in [
        (&items[0], 23, "named", "N", true),
        (&items[1], 24, "positional", "P", false),
    ] {
        assert_eq!(item.id.unwrap().get(), id);
        assert_eq!(item.label, label);
        assert_eq!(item.shortcut.as_deref(), Some(shortcut));
        assert_eq!(item.context["item"], label);
        assert_eq!(item.disabled, disabled);
        assert_eq!(item.separator, !disabled);
        assert_eq!(item.actions.as_slice(), std::slice::from_ref(&expected));
    }
    runtime
        .eval(r#"(menu (action (hash "$yinz-bytes" "AID/")))"#)
        .unwrap();
    let literal = take_command(&commands);
    let mut menu_with_marker = menu;
    *menu_with_marker
        .pointer_mut(
            "/SetContextMenu/items/1/3/0/SkipConfirm/action/SkipConfirm/action/SearchInput/input",
        )
        .unwrap() = json!({"$yinz-bytes":"AID/"});
    assert_eq!(literal, menu_with_marker);
    let error = binary::decode_command(literal).unwrap_err();
    assert_eq!(error.to_string(), "decode plugin command");
    assert!(format!("{error:#}").contains("invalid type: map, expected a sequence"));
}

#[test]
fn command_depth_keeps_bridge_and_mock_limits() {
    let (mut runtime, commands) = recording_runtime();
    runtime.eval(MENU).unwrap();
    runtime.eval("(send 28)").unwrap();
    let wire = take_command(&commands);
    let mut action = &wire["SetContextMenu"]["items"][0]["actions"][0];
    for _ in 0..28 {
        action = &action["SkipConfirm"]["action"];
    }
    assert_eq!(action["SearchInput"]["input"], json!([0, 128, 255]));
    assert_bridge_rejection(
        &mut runtime,
        &commands,
        "(send 29)",
        "JSON bridge nesting exceeds 64",
    );

    let nested = |depth| (0..depth).fold(Value::Null, |value, _| Value::Array(vec![value]));
    assert_eq!(
        binary::expand_command_bytes(nested(64)).unwrap(),
        nested(64)
    );
    assert_eq!(
        binary::expand_command_bytes(nested(65))
            .unwrap_err()
            .to_string(),
        "command nesting exceeds 64"
    );
}

#[test]
fn command_aggregate_byte_budget_counts_all_compact_leaves() {
    let (mut runtime, commands) = recording_runtime();
    runtime
        .eval(
            r#"
        (define (send first second unicode)
          (define mutations (list (hash "Put" (hash "entity" "blobs"
            "uid" (if unicode "🙂" json-null) "expect_rev" json-null
            "values" (list (list "a" (hash "Blob" (make-bytes first 197)))
                           (list "b" (hash "Blob" (make-bytes second 231))))))))
          (yinz-command (hash "DataApply" (if unicode (hash "mutations" mutations)
                    (hash "namespace" json-null "mutations" mutations)))))
    "#,
        )
        .unwrap();
    for (first, second, unicode, accepted) in [
        (8_388_608, 7_340_032, false, true),
        (7_340_032, 8_388_608, false, true),
        (8_388_608, 8_388_608, false, false),
        (8_388_608, 8_388_581, false, true),
        (8_388_608, 8_388_582, false, false),
        (8_388_608, 8_388_581, true, true),
        (8_388_608, 8_388_582, true, false),
    ] {
        let flag = if unicode { "#t" } else { "#f" };
        let source = format!("(send {first} {second} {flag})");
        if accepted {
            runtime.eval(&source).unwrap();
            let mut wire = take_command(&commands);
            let put = &mut wire["DataApply"]["mutations"][0]["Put"];
            for (index, len, byte) in [(0, first, 197), (1, second, 231)] {
                let field = &mut put["values"][index][1]["Blob"];
                assert_marker_fill(field, len, byte);
                *field = Value::Null;
            }
            let uid = if unicode { json!("🙂") } else { Value::Null };
            let mutations = json!([{"Put":{"entity":"blobs","uid":uid,"expect_rev":null,
                "values":[["a",{"Blob":null}],["b",{"Blob":null}]]}}]);
            let expected = if unicode {
                json!({"DataApply":{"mutations":mutations}})
            } else {
                json!({"DataApply":{"namespace":null,"mutations":mutations}})
            };
            assert_eq!(wire, expected);
        } else {
            assert_bridge_rejection(
                &mut runtime,
                &commands,
                &source,
                "JSON bridge value exceeds size limit",
            );
        }
    }
}

#[test]
fn bare_data_fetch_preserves_numeric_object_row_key() {
    let mut runtime = Runtime::new(|_, _, command| {
        assert_eq!(command, json!({"DataFetch":{}}));
        Ok(
            json!({"columns":["blob"],"rows":{"01":[{"Blob":{"$yinz-bytes":"AID/"}}]},
            "truncated":false,"next_cursor":null}),
        )
    })
    .unwrap();
    assert_eq!(
        runtime
            .eval(
                r#"
        (define fetched (yinz-command (hash "DataFetch" (hash))))
        (define blob (hash-ref (car (hash-ref (hash-ref fetched "rows") "01")) "Blob"))
        (list (bytevector? blob) (bytes-length blob) (bytes->list blob))
    "#
            )
            .unwrap()
            .values
            .last()
            .unwrap(),
        "(#true 3 (0 128 255))"
    );
}

#[test]
fn shared_codec_values_keep_scheme_bytevectors_lists_hashes_and_null() {
    use yinz_plugin_protocol::{encode_event, encode_reply, SuccessReply};
    use yinz_types::data::{CommandType, Event, PaneGitProbe};

    let kind = CommandType::GetPaneGitProbe;
    let named = encode_reply(
        &kind,
        SuccessReply::GetPaneGitProbe(Some(PaneGitProbe {
            host: "remote".into(),
            cwd: "/src".into(),
            exit_code: Some(128),
            metadata: vec![0, 128, 255],
            config: vec![255, 0],
        })),
    )
    .unwrap();
    let pending = encode_reply(&kind, SuccessReply::GetPaneGitProbe(None)).unwrap();
    let mut git = [
        named,
        json!(["remote", "/src", 128, [0, 128, 255], [255, 0]]),
        pending,
    ]
    .into_iter();
    let mut runtime = Runtime::new(move |_, _, cmd| {
        if cmd.get("GetPaneGitProbe").is_some() {
            Ok(git.next().unwrap())
        } else if cmd.get("FsRead").is_some() {
            Ok(json!([0, 128, 255]))
        } else {
            encode_reply(
                &CommandType::GetPluginIds,
                SuccessReply::Json(json!({"$yinz-bytes":"%%%","array":[0,255]})),
            )
        }
    })
    .unwrap();
    for (code, result) in [
        (
            r#"(let* ((probe (yinz-command (hash "GetPaneGitProbe" (hash))))
                   (metadata (hash-ref probe "metadata")) (config (hash-ref probe "config")))
              (list (bytevector? metadata) (bytevector? config)
                    (bytes->list metadata) (bytes->list config)))"#,
            "(#true #true (0 128 255) (255 0))",
        ),
        (
            r#"(let* ((probe (yinz-command (hash "GetPaneGitProbe" (hash))))
                   (metadata (list-ref probe 3)) (config (list-ref probe 4)))
              (list (list? metadata) (list? config) metadata config))"#,
            "(#true #true (0 128 255) (255 0))",
        ),
        (
            r#"(json-null? (yinz-command (hash "GetPaneGitProbe" (hash))))"#,
            "#true",
        ),
        (
            r#"(let ((data (yinz-command (hash "FsRead" (hash)))))
              (list (bytevector? data) (bytes->list data)))"#,
            "(#true (0 128 255))",
        ),
        (
            r#"(let ((ordinary (yinz-command "GetPluginIds")))
              (list (string=? (hash-ref ordinary "$yinz-bytes") "%%%")
                    (list? (hash-ref ordinary "array")) (hash-ref ordinary "array")))"#,
            "(#true #true (0 255))",
        ),
    ] {
        assert_eq!(runtime.eval(code).unwrap().values, [result]);
    }
    runtime
        .eval("(define seen #f) (define (update event) (set! seen event) #f)")
        .unwrap();
    runtime
        .update(
            encode_event(&Event::RunCommandResult(
                Some(4),
                vec![0, 128, 255],
                vec![255, 0],
                Default::default(),
            ))
            .unwrap(),
        )
        .unwrap();
    assert_eq!(
        runtime
            .eval(
                r#"(let* ((reply (hash-ref seen "RunCommandResult"))
        (out (list-ref reply 1)) (err (list-ref reply 2)))
        (list (bytevector? out) (bytevector? err) (bytes->list out) (bytes->list err)))"#
            )
            .unwrap()
            .values,
        ["(#true #true (0 128 255) (255 0))"]
    );
}

#[test]
fn large_git_reply_inbound_aggregate_boundary() {
    use yinz_plugin_protocol::{encode_reply, SuccessReply};
    use yinz_types::data::{CommandType, PaneGitProbe};

    for extra in [0, 1] {
        let half = binary::MAX_BYTES / 2;
        let wire = encode_reply(
            &CommandType::GetPaneGitProbe,
            SuccessReply::GetPaneGitProbe(Some(PaneGitProbe {
                host: "remote".into(),
                cwd: "/src".into(),
                exit_code: Some(128),
                metadata: vec![128; half],
                config: vec![255; half + extra],
            })),
        )
        .unwrap();
        let mut once = Some(wire);
        let mut runtime = Runtime::new(move |_, _, cmd| {
            assert_eq!(cmd, json!({"GetPaneGitProbe":{}}));
            Ok(once.take().unwrap())
        })
        .unwrap();
        let result = runtime.eval(
            r#"
            (let* ((reply (yinz-command (hash "GetPaneGitProbe" (hash))))
                   (metadata (hash-ref reply "metadata")) (config (hash-ref reply "config")))
              (list (bytevector? metadata) (bytevector? config) (bytes-length metadata)
                    (bytes-length config) (bytes-ref metadata 0) (bytes-ref metadata 33554431)
                    (bytes-ref config 0) (bytes-ref config 33554431)))
        "#,
        );
        if extra == 0 {
            assert_eq!(
                result.unwrap().values,
                ["(#true #true 33554432 33554432 128 128 255 255)"]
            );
        } else {
            let error = format!("{:#}", result.unwrap_err());
            assert!(error.contains("binary payload exceeds 64 MiB"), "{error}");
            assert_eq!(runtime.eval("(+ 1 2)").unwrap().values, ["3"]);
        }
    }
}

#[test]
fn typed_reply_sdk_and_steel_bridge_share_bare_wire() {
    use yinz_plugin_protocol::{
        decode_typed_reply, encode_typed_reply, DumpSessionLayout, TypedReply,
    };
    use yinz_types::data::{CommandType, PaneGitProbe};
    let git = CommandType::GetPaneGitProbe;
    let expected = TypedReply::GitProbe(Some(PaneGitProbe {
        host: "remote".into(),
        cwd: "/src".into(),
        exit_code: Some(128),
        metadata: vec![0, 128, 255],
        config: vec![255, 0],
    }));
    let literal = json!({"host":"remote","cwd":"/src","exit_code":128,"metadata":{"$yinz-bytes":"AID/"},"config":{"$yinz-bytes":"/wA="}});
    assert_eq!(decode_typed_reply(&git, literal.clone()).unwrap(), expected);
    let wire = encode_typed_reply(&git, expected).unwrap();
    assert_eq!(wire, literal);
    let pending = encode_typed_reply(&git, TypedReply::GitProbe(None)).unwrap();
    assert_eq!(pending, Value::Null);
    let layout = CommandType::DumpSessionLayout;
    let dump = TypedReply::DumpSessionLayout(DumpSessionLayout {
        layout: "layout {}".into(),
        metadata: None,
    });
    let expected_wire = json!({"layout":"layout {}","metadata":null});
    assert_eq!(
        decode_typed_reply(&layout, expected_wire.clone()).unwrap(),
        dump
    );
    let dump = encode_typed_reply(&layout, dump).unwrap();
    assert_eq!(dump, expected_wire);
    let mut probes = [wire, pending].into_iter();
    let mut runtime = Runtime::new(move |_, _, command| {
        if command.get("GetPaneGitProbe").is_some() {
            Ok(probes.next().unwrap())
        } else {
            Ok(dump.clone())
        }
    })
    .unwrap();
    assert_eq!(
        runtime
            .eval(
                r#"
        (define git (yinz-command (hash "GetPaneGitProbe" (hash))))
        (define dump (yinz-command (hash "DumpSessionLayout" (hash))))
        (list (hash-ref git "cwd")
              (bytevector? (hash-ref git "metadata"))
              (bytes->list (hash-ref git "metadata"))
              (bytes->list (hash-ref git "config"))
              (json-null? (yinz-command (hash "GetPaneGitProbe" (hash))))
              (string=? (hash-ref dump "layout") "layout {}")
              (json-null? (hash-ref dump "metadata")))
    "#
            )
            .unwrap()
            .values,
        [r#"("/src" #true (0 128 255) (255 0) #true #true #true)"#]
    );
}

const MENU: &str = r#"
        (define (nest left action)
          (if (= left 0) action
              (nest (- left 1) (hash "SkipConfirm" (hash "action" action)))))
        (define (send wrappers)
          (yinz-command (hash "SetContextMenu" (hash "request_id" 13 "items"
            (list (hash "actions" (list (nest wrappers (hash "SearchInput" (hash "input" (bytes 0 128 255)))))))))))
    "#;

#[test]
fn raw_actor_preserves_scoped_command_budget() {
    let (mut runtime, commands) = recording_runtime();
    runtime.eval(MENU).unwrap();
    for raw in [
        Value::Null,
        json!(0),
        json!(2),
        json!({"id":2,"generation":"e28a2613-873e-4ec0-97c9-03904a897cf0"}),
        json!(false),
    ] {
        runtime
            .invoke("yinz-async-enter", vec![raw.clone()])
            .unwrap();
        let limit = if raw == false { 28 } else { 27 };
        for n in [limit, limit + 1, 1] {
            let source = format!("(send {n})");
            if n > limit {
                assert_bridge_rejection(
                    &mut runtime,
                    &commands,
                    &source,
                    "JSON bridge nesting exceeds 64",
                );
                continue;
            }
            runtime.eval(&source).unwrap();
            let (actor, id, wire) = take_call(&commands);
            assert_eq!(
                actor.map(crate::worker::Actor::into_sdk),
                (raw != false && !raw.is_null()).then(|| raw.clone())
            );
            assert_eq!(id, None);
            let mut action = &wire["SetContextMenu"]["items"][0]["actions"][0];
            for _ in 0..n {
                action = &action["SkipConfirm"]["action"];
            }
            assert_eq!(action["SearchInput"]["input"], json!([0, 128, 255]));
        }
    }
    runtime
        .eval(r#"(yinz-wait-for-permissions '("ReadFiles"))"#)
        .unwrap();
    let commands = commands.lock().unwrap();
    assert_eq!(commands.len(), 2);
    assert_eq!(
        commands[1],
        (
            None,
            None,
            json!({"RequestPluginPermissions":["ReadFiles"]})
        )
    );
}
