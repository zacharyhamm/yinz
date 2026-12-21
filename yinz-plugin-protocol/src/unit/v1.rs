use crate::v1::*;

fn goldens<T: serde::de::DeserializeOwned + serde::Serialize + PartialEq + std::fmt::Debug>(
    data: &str,
    n: usize,
) {
    let messages: Vec<T> = serde_json::from_str(data).unwrap();
    assert_eq!(messages.len(), n);
    for (expected, msg) in data.lines().skip(1).zip(messages) {
        let literal = expected.trim_end_matches(',');
        let frame = CODEC.encode_json(&msg).unwrap();
        assert_eq!(&frame[..4], &(literal.len() as u32).to_be_bytes());
        assert_eq!(std::str::from_utf8(&frame[4..]).unwrap(), literal);
        assert_eq!(CODEC.read_json::<T>(&mut &frame[..]).unwrap(), msg);
    }
}
#[test]
fn v1_all_message_goldens() {
    goldens::<HostMessage>(include_str!("v1/host.json"), 25);
    let data = include_str!("v1/runner.json");
    goldens::<RunnerMessage>(data, 22);
    let messages: Vec<RunnerMessage> = serde_json::from_str(data).unwrap();
    let hosts: Vec<HostMessage> = serde_json::from_str(include_str!("v1/host.json")).unwrap();
    let HostMessage::Initialize(parent) = &hosts[1] else {
        panic!()
    };
    // Check the nested successes against the commands in the opposite direction.
    for (call, reply) in [(&messages[1], &hosts[22]), (&messages[3], &hosts[24])] {
        let (RunnerMessage::HostCall(call), HostMessage::HostReply(reply)) = (call, reply) else {
            panic!("expected HostCall and HostReply")
        };
        assert_eq!(call.exchange_id, reply.exchange_id);
        assert_eq!(reply.next_id, call.exchange_id + 1);
        let kind = (&crate::decode_command(call.command.clone()).unwrap()).into();
        let payload = reply.reply.clone().unwrap();
        let crate::TypedReply::PluginIds(ids) = crate::decode_typed_reply(&kind, payload).unwrap()
        else {
            panic!("expected PluginIds")
        };
        assert_eq!(ids.plugin_id.get(), parent.plugin.id);
        assert_eq!(ids.client_id.get(), 2);
    }
    let HostMessage::Initialize(worker) = &hosts[2] else {
        panic!()
    };
    let RunnerMessage::Finished(mut limit) = messages[11].clone() else {
        panic!()
    };
    let HostMessage::Call(call) = &hosts[3] else {
        panic!()
    };
    let mut session = Session::negotiate(&Hello::default(), Ready::fixture()).unwrap();
    session.initialize(parent).unwrap();
    // Only module evaluation reports the limit; a later call cannot.
    let mut loading = session.clone();
    loading
        .finish(&mut Finished::success(2, Value::Unit))
        .unwrap();
    loading.call(call).unwrap();
    limit.exchange_id = 3;
    assert!(loading.finish(&mut limit.clone()).is_err());
    limit.exchange_id = 2;
    assert_eq!(limit.value.as_ref().unwrap_err(), EVAL_LIMIT);
    let mut bad = limit.clone();
    bad.value = Err("error".into());
    assert!(session.finish(&mut bad).is_err());
    session.finish(&mut limit).unwrap();
    assert!(session.failed());
    // Small examples use an exact-fit frame budget to require alternate ports.
    for message in &messages[20..] {
        let RunnerMessage::Finished(mut f) = message.clone() else {
            panic!()
        };
        let mut session = Session::negotiate(&Hello::default(), Ready::fixture()).unwrap();
        session.initialize(worker).unwrap();
        session
            .finish_with(
                &mut f,
                PortLimits {
                    frame: measure(message).unwrap(),
                    ..PORTS
                },
            )
            .unwrap();
        assert_eq!(
            f.worker_init.unwrap().eval.output,
            Port::Text("\0".repeat(9))
        );
    }
}
#[test]
fn v1_strict_shapes_and_session_transitions() {
    let bad = [
        r#"{"HostCall":{"exchange_id":2,"actor":[7,null],"permission_id":null,"command":"x"}}"#,
        r#"{"Future":null}"#,
        r#"{"Ready":[1,1,{},[]]}"#,
        r#"{"Ready":{"exchange_id":1,"version":1,"runner":{"name":"a","version":"v"},"capabilities":null}}"#,
        r#"{"HostCall":{"exchange_id":1,"command":"x"}}"#,
        r#"{"HostCall":{"exchange_id":1,"exchange_id":2,"permission_id":null,"command":"x"}}"#,
        r#"{"Finished":{"exchange_id":1,"value":{"Ok":"Unit"},"render_requested":0,"loaded":false,"output":"","diagnostics":""}}"#,
    ];
    for text in bad {
        assert!(
            serde_json::from_str::<RunnerMessage>(text).is_err(),
            "{text}"
        )
    }
    for text in [
        r#"{"Tick":null}"#,
        r#"{"Load":[{},true]}"#,
        r#"{"Update":{"event":null},"Update":{"event":1}}"#,
        r#"{"Eval":{"source":"42"}}"#,
    ] {
        assert!(serde_json::from_str::<Operation>(text).is_err(), "{text}");
    }
    assert!(serde_json::from_str::<Value>(r#"{"Unit":null}"#).is_err());
    let mut r = Ready::fixture();
    let mut retired = r.clone();
    retired.capabilities.push("yinz-steel-native/1".into());
    assert!(Session::negotiate(&Hello::default(), retired).is_err());
    assert!(!r.capabilities.iter().any(|name| name == "eval"));
    // An unknown name is ignored, including one an older runner still advertises.
    r.capabilities.extend(["future", "eval"].map(String::from));
    let mut s = Session::negotiate(&Hello::default(), r).unwrap();
    assert!(!s.ready().supports("future") && !s.ready().supports("eval"));
    let messages: Vec<HostMessage> = serde_json::from_str(include_str!("v1/host.json")).unwrap();
    let HostMessage::Initialize(init) = &messages[1] else {
        panic!()
    };
    let HostMessage::Call(call) = &messages[3] else {
        panic!()
    };
    assert!(s.call(call).is_err());
    s.initialize(init).unwrap();
    assert!(s.initialize(init).is_err());
    assert!(s.finish(&mut Finished::success(1, Value::Unit)).is_err());
    s.finish(&mut Finished::success(2, Value::Unit)).unwrap();
    s.call(call).unwrap();
    for id in 3..5 {
        let c = HostCall {
            exchange_id: id,
            actor: None,
            permission_id: None,
            command: Json::Null,
        };
        assert!(s.host_call(&c).unwrap());
        assert!(s.host_call(&c).is_err());
        assert!(s.finish(&mut Finished::success(id, Value::Unit)).is_err());
        s.reply(&HostReply {
            exchange_id: id,
            next_id: id + 1,
            reply: Err("no".into()),
        })
        .unwrap();
        assert!(s.host_call(&c).is_err());
    }
    assert!(s
        .finish(&mut Finished::success(5, Value::Unchanged))
        .is_err());
    s.finish(&mut Finished::success(5, Value::Unit)).unwrap();
    assert!(s.finish(&mut Finished::success(5, Value::Unit)).is_err());

    for named in [false, true] {
        let mut state = Session::negotiate(&Hello::default(), Ready::fixture()).unwrap();
        let HostMessage::Initialize(worker) = &messages[2] else {
            panic!()
        };
        state.initialize(if named { worker } else { init }).unwrap();
        let mut runner = state.clone();
        runner.complete_sent(false).unwrap();
        let mut error = Finished::success(state.current(), Value::Unit);
        error.value = Err("failed".into());
        error.busy = named.then_some(false);
        if named {
            assert!(state.clone().finish(&mut error).is_err());
            error.worker_init = Some(WorkerInit {
                phase: Phase::Bind,
                eval: Capture {
                    output: Port::Text(String::new()),
                    diagnostics: Port::Text(String::new()),
                },
            });
        }
        state.finish(&mut error).unwrap();
        for mut endpoint in [state, runner] {
            let mut next = call.clone();
            next.operation = Operation::Tick;
            next.exchange_id = endpoint.next_id().unwrap();
            assert!(endpoint.failed());
            assert!(endpoint.call(&next).is_err());
        }
    }
}
#[test]
fn v1_bare_codecs_and_opaque_json() {
    use yinz_types::data::Event as Guest;
    let guest = Guest::PaneOutput {
        pane_id: 1,
        data: vec![0, 255],
        context: Default::default(),
    };
    let event = crate::encode_event(&guest).unwrap();
    assert_eq!(event["PaneOutput"]["data"], json!({"$yinz-bytes":"AP8="}));
    assert_eq!(crate::decode_event(event).unwrap(), guest);
    let msg = HostMessage::HostReply(HostReply {
        exchange_id: 3,
        next_id: 4,
        reply: Ok(json!({"$yinz-bytes":"%%%"})),
    });
    assert_eq!(
        CODEC
            .read_json::<HostMessage>(&mut CODEC.encode_json(&msg).unwrap().as_slice())
            .unwrap(),
        msg
    );
}
#[test]
fn v1_strict_named_capture_forms_and_limits() {
    let limits = PortLimits {
        frame: 8192,
        display: 2048,
        log: 256,
    };
    let mut f = Finished::success(u64::MAX, Value::Unit);
    f.busy = Some(false);
    f.worker_init = Some(WorkerInit {
        phase: Phase::Bind,
        eval: Capture {
            output: Port::Text("\0".repeat(1024)),
            diagnostics: Port::Text("logA".into()),
        },
    });
    f.output = Port::Text("\0".repeat(1024));
    f.diagnostics = Port::Text("logB".into());
    for (result, plain, short) in [
        (Ok(Value::Unit), 12518, 2998),
        (Err("bind failed".into()), 12526, 3006),
    ] {
        f.value = result;
        assert_eq!(measure(&f).unwrap() + 13, plain);
        let mut g = f.clone();
        assert_eq!(g.select_named(limits).unwrap(), short);
        let bytes = CODEC.encode_json(&RunnerMessage::Finished(g)).unwrap();
        assert_eq!(bytes.len(), short + 4);
        let RunnerMessage::Finished(mut g) = CODEC.read_json(&mut bytes.as_slice()).unwrap() else {
            panic!()
        };
        g.validate_named(limits).unwrap();
        assert_eq!(g, f);
    }
    for n in [5197, 5198] {
        let mut g = f.clone();
        g.value = Err("e".repeat(n));
        let size = g.select_named(limits).unwrap();
        assert_eq!(g.error_detail.is_some(), n == 5198);
        if n == 5197 {
            assert_eq!(size, 8192)
        }
        g.validate_named(limits).unwrap();
        assert_eq!(g.worker_init, f.worker_init);
    }
    for s in ["AA", "AB==", "AA= ", "_A==", "/w==", "AAA==="] {
        let port: Port = serde_json::from_value(json!({"base64_utf8":s})).unwrap();
        assert!(port.into_text(8).is_err());
    }
    for v in [
        json!(["AA=="]),
        json!({"base64_utf8":"AA==","x":1}),
        Json::Null,
    ] {
        assert!(serde_json::from_value::<Port>(v).is_err())
    }
    let mut bad = f.clone();
    bad.diagnostics = Port::Text("x".repeat(257));
    assert!(bad.validate_named(limits).is_err());
    f.value = Err("x".repeat(6000));
    f.select_named(limits).unwrap();
    assert_eq!(
        f.error_detail,
        Some(ErrorDetail::InitErrorLimit(Origin::Bind))
    );
}
