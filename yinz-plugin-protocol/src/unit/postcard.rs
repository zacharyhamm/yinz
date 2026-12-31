use super::negotiation::tests::negotiate_revision;
use super::*;
use crate::v1;
use std::collections::{BTreeMap, BTreeSet};
use Direction::{HostToRunner, RunnerToHost};

fn handshake() -> Handshake {
    let mut ready = v1::Ready::fixture();
    ready.capabilities.push(CAPABILITY.into());
    Handshake::after_ready(&ready).unwrap()
}

#[test]
fn postcard_inventory_transcript_and_documented_registry_are_current() {
    let mut lines = include_str!("postcard/transcript.jsonl").lines();
    let v1::HostMessage::Hello(hello) = serde_json::from_str(lines.next().unwrap()).unwrap() else {
        panic!()
    };
    let v1::RunnerMessage::Ready(ready) = serde_json::from_str(lines.next().unwrap()).unwrap()
    else {
        panic!()
    };
    let session = v1::Session::negotiate(&hello, ready).unwrap();
    let host = Handshake::after_ready(session.ready()).unwrap();
    let offer = host.offer().unwrap();
    let (reply, runner) = handshake().respond(&offer).unwrap();
    let negotiated = host.accept(&reply).unwrap().unwrap();
    assert_eq!(session.next_id().unwrap(), 2);
    let mut highest = BTreeMap::new();
    for entry in REGISTRY.iter() {
        let revision = highest.entry(entry.id).or_insert(0);
        *revision = entry.revision.max(*revision);
    }
    let expected = highest.into_iter().collect::<Vec<_>>();
    for peer in [negotiated, runner.unwrap()] {
        let mut selected = peer
            .entries()
            .map(|e| (e.id, e.revision))
            .collect::<Vec<_>>();
        selected.sort_unstable();
        assert_eq!(selected, expected);
    }
    for frame in [offer, reply] {
        assert_eq!(&frame[HEADER_LEN..], lines.next().unwrap().as_bytes());
    }
    assert_eq!(lines.next(), None);
    let rows = REGISTRY
        .iter()
        .map(|e| {
            format!(
                "| {} | {} | {:?} | {} | {} |",
                e.id,
                e.name,
                e.direction,
                e.revision,
                if e.required { "yes" } else { "no" }
            )
        })
        .collect::<Vec<_>>();
    let docs = include_str!("../../../docs/PLUGIN_POSTCARD.md");
    assert!(docs.contains(&rows.join("\n")));
}

#[test]
fn reject_reuse_and_detect_nested_drift_even_if_both_peers_agree() {
    assert!(check_ids(&[1, 2, 1]).is_err());
    assert!(check_ids(&[RETIRED_IDS[0]]).is_err());
    let e = REGISTRY.iter().find(|e| e.name == "HostCall").unwrap();
    let published: serde_json::Value = serde_json::from_str(
        include_str!("postcard/transcript.jsonl")
            .lines()
            .nth(2)
            .unwrap(),
    )
    .unwrap();
    let pinned = published["PostcardOffer"]["revisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == e.id)
        .unwrap();
    assert_eq!(pinned["identity"], e.identity);
    for (from, to) in [
        ("id:var-u32", "id:var-u64"),
        ("1=Bytes", "4=Bytes"),
        ("option(0:none", "option(0:default"),
        ("len+raw-bytes", "base64"),
        (
            "Actor{id:var-u32,generation:option(0:none,1:len+utf8)}",
            "Actor{generation:option(0:none,1:len+utf8),id:var-u32}",
        ),
    ] {
        let drift = e.layout.replace(from, to);
        let changed = || identity(e.id, e.name, e.direction, e.revision, &drift);
        let (host, runner) = (changed(), changed());
        assert_eq!(host, runner);
        assert_ne!(pinned["identity"], host, "{from}");
    }
}

fn call() -> Call<'static> {
    Call {
        exchange_id: 3,
        generation: 7,
        actor: Some(Actor {
            id: 2,
            generation: None,
        }),
        restore: false,
        continued: true,
    }
}

fn samples() -> Vec<Packet<'static>> {
    use yinz_types::{data::Event, input::actions::Action};
    static USER: LazyLock<Event> = LazyLock::new(|| {
        Event::UserAction(
            Action::SkipConfirm {
                action: Box::new(Action::OpenSessions),
            },
            7.into(),
            None,
            None,
        )
    });
    static CHANGED: LazyLock<Event> =
        LazyLock::new(|| crate::event_tests::changed(vec![255, 0], vec![]));
    static WRITE: LazyLock<yinz_types::data::PluginCommand> =
        LazyLock::new(|| yinz_types::data::PluginCommand::FsWrite {
            path: "/data/f".into(),
            contents: vec![255, 0, 128],
            append: true,
            create_dirs: false,
        });
    let change = || DeliveryV6 {
        call: call(),
        event: EventV6::project(&CHANGED).unwrap(),
    };
    let delivery = || Delivery {
        call: call(),
        payload: Data::Json(Json("{}")),
    };
    static PROVIDERS: LazyLock<Vec<yinz_types::agent::provider::AgentProvider>> =
        LazyLock::new(|| vec![providers::frozen_provider()]);
    let changed_providers = || DeliveryV7 {
        call: call(),
        event: EventV7::AgentProvidersChanged(Vec::project(&*PROVIDERS).unwrap()),
    };
    vec![
        Packet::Initialize(Initialize {
            exchange_id: 2,
            plugin_id: 3,
            location: Json(r#"{"File":"/a"}"#),
            generation: 7,
            role: Role::Parent(()),
            entry: Some("/a"),
            root: "/",
            binary: "yinz",
            session: None,
            incarnation: None,
            runner: Json("null"),
        }),
        Packet::HostCall(HostCall {
            exchange_id: 3,
            actor: Some(None),
            permission_id: Some("p"),
            command: Data::Object(vec![Field {
                name: "Write",
                value: Child(Data::Bytes(Bytes(&[0, 255, 128]))),
            }]),
        }),
        Packet::HostCallV2(BoundCall {
            exchange_id: 3,
            actor: Some(None),
            permission_id: None,
            model: Model::String(()),
            command: Json(r#""GetYinzVersion""#),
        }),
        Packet::HostCallV3(CallV3 {
            exchange_id: 3,
            actor: Some(None),
            permission_id: None,
            command: RequestV3::Configuration(Box::new(ConfigCommand::GetLayoutDir(()))),
        }),
        Packet::HostCallV4(CallV4 {
            exchange_id: 3,
            actor: Some(None),
            permission_id: None,
            command: RequestV4::Service(Box::new(ServiceCommand::project(&WRITE).unwrap())),
        }),
        Packet::HostCallV5(CallV5 {
            exchange_id: 3,
            actor: Some(None),
            permission_id: None,
            command: RequestV5::RegisterAgentProvider(Box::new(
                AgentProviderV2::project(&PROVIDERS[0]).unwrap(),
            )),
        }),
        Packet::HostReply(HostReply {
            exchange_id: 3,
            next_id: 4,
            reply: Reply::Ok(Data::Json(Json("true"))),
        }),
        Packet::HostReplyV2(BoundReply {
            exchange_id: 3,
            next_id: 4,
            reply: Answer::Ok(Success {
                model: Model::String(()),
                value: Json(r#""1.0""#),
            }),
        }),
        Packet::HostReplyV3(ReplyV3 {
            exchange_id: 3,
            next_id: 4,
            reply: AnswerV3::Configuration(Box::new(ConfigSuccess::String("/l"))),
        }),
        Packet::HostReplyV4(ReplyV4 {
            exchange_id: 3,
            next_id: 4,
            reply: AnswerV4::Service(Box::new(ServiceSuccess::FsWrite(true))),
        }),
        Packet::HostReplyV5(ReplyV5 {
            exchange_id: 3,
            next_id: 4,
            reply: AnswerV5::GetAgentProviders(Vec::project(&*PROVIDERS).unwrap()),
        }),
        Packet::Finished(Finished {
            exchange_id: 4,
            value: Completion::Unit(()),
            render_requested: false,
            loaded: true,
            output: "",
            diagnostics: "",
            busy: None,
            worker_init: None,
            error_detail: None,
            edit: None,
        }),
        Packet::FinishedV2(Terminal {
            exchange_id: 4,
            value: Outcome::Names(vec!["abc"]),
            render_requested: false,
            loaded: false,
            output: "",
            diagnostics: "",
            busy: None,
            worker_init: None,
            error_detail: None,
            edit: None,
        }),
        Packet::Load(Load {
            call: call(),
            configuration: Json("{}"),
            initial_render: true,
        }),
        Packet::LoadV2(ConfiguredLoad {
            call: call(),
            configuration: vec![Pair {
                key: "a",
                value: "b",
            }],
            initial_render: true,
        }),
        Packet::Update(delivery()),
        Packet::UpdateV2(EventDelivery {
            call: call(),
            event: EventBody::Unit("Tick"),
        }),
        Packet::UpdateV3(DeliveryV3 {
            call: call(),
            event: EventV3::Report(Box::new(Report::InputReceived(()))),
        }),
        Packet::UpdateV4(DeliveryV4 {
            call: call(),
            event: EventV4::Report(Box::new(Report::InputReceived(()))),
        }),
        Packet::UpdateV5(DeliveryV5 {
            call: call(),
            event: EventV5::project(&USER).unwrap(),
        }),
        Packet::UpdateV6(change()),
        Packet::UpdateV7(changed_providers()),
        Packet::Tick(call()),
        Packet::RetireClient(RetireClient {
            call: call(),
            client: Actor {
                id: 128,
                generation: Some("g"),
            },
        }),
        Packet::PermissionResult(PermissionResult {
            call: call(),
            id: "p",
            outcome: Permission::Denied(()),
        }),
        Packet::Unload(call()),
        Packet::UnloadStatus(call()),
        Packet::Cancel(call()),
        Packet::Render(Render {
            call: call(),
            rows: 24,
            columns: 132,
        }),
        Packet::Pipe(delivery()),
        Packet::PipeV2(Pipe {
            call: call(),
            source: Source::Plugin(3),
            name: "x",
            payload: Some("y"),
            args: vec![],
            private: true,
            pane: Some(Pane::Terminal(5)),
            reply: None,
        }),
        Packet::Palette(delivery()),
        Packet::PaletteV2(Palette {
            call: call(),
            message: Json("{}"),
        }),
        Packet::Web(delivery()),
        Packet::WebV2(Web {
            call: call(),
            request: Json("{}"),
        }),
        Packet::Describe(delivery()),
        Packet::DescribeV2(Describe {
            call: call(),
            configuration: vec![],
        }),
        Packet::DescribeNames(call()),
        Packet::Message(Message {
            call: call(),
            name: "x",
            payload: "y",
        }),
        Packet::Event(delivery()),
        Packet::EventV2(EventDelivery {
            call: call(),
            event: EventBody::Tagged(Tagged {
                name: "X",
                body: Data::Json(Json("1")),
            }),
        }),
        Packet::EventV3(DeliveryV3 {
            call: call(),
            event: EventV3::Report(Box::new(Report::InputReceived(()))),
        }),
        Packet::EventV4(DeliveryV4 {
            call: call(),
            event: EventV4::Report(Box::new(Report::InputReceived(()))),
        }),
        Packet::EventV5(DeliveryV5 {
            call: call(),
            event: EventV5::InitialKeybinds(vec![]),
        }),
        Packet::EventV6(change()),
        Packet::EventV7(changed_providers()),
        Packet::ControlCall(ControlCall {
            exchange_id: 3,
            actor: Some(Some(Actor {
                id: 7,
                generation: Some("g"),
            })),
            permission_id: None,
            model: ControlModel::Boolean(()),
            command: Box::new(Control::DeleteConfirmedSession(
                controls::DeleteConfirmedSession {
                    session: "work",
                    generation: "save-2",
                },
            )),
        }),
        Packet::ControlSuccess(ControlSuccess {
            exchange_id: 3,
            next_id: 4,
            value: Box::new(ControlValue::Boolean(true)),
        }),
    ]
}

fn hex_digest(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut hex = String::new();
    for byte in bytes {
        write!(&mut hex, "{byte:02x}").unwrap();
    }
    hex
}

#[test]
fn postcard_inventory_every_revision_reads_and_writes_its_frozen_frame() {
    let frames = include_str!("postcard/frames.hex")
        .lines()
        .collect::<Vec<_>>();
    assert_eq!(frames.len(), REGISTRY.len());
    let samples = samples();
    assert_eq!(samples.len(), frames.len());
    // Freeze the published (identity, length-prefixed frame) pairs even if
    // somebody regenerates the transcript and frames from a changed codec.
    // Append future revisions without changing this historical set.
    let historical = [
        1, 4, 4, 2, 2, 6, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 1, 1, 6, 1, 1,
    ];
    let mut archive = BTreeMap::new();
    for (entry, (hex, packet)) in REGISTRY.iter().zip(frames.into_iter().zip(samples)) {
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(packet.key(), (entry.id, entry.revision));
        let direction = match entry.direction {
            HostToRunner => 1,
            RunnerToHost => 2,
        };
        let contract = format!(
            "postcard/1;dir={direction};id={};name={};revision={};\
             len=var-u32;tag=var-u32;items=65536;depth=32;allocation=8388608;{}",
            entry.id, entry.name, entry.revision, entry.layout,
        );
        assert_eq!(entry.identity, hex_digest(&Sha256::digest(contract)));
        if historical
            .get(usize::from(entry.id) - 1)
            .is_some_and(|&max| entry.revision <= max)
        {
            archive.insert(packet.key(), (entry.identity.as_bytes(), bytes.clone()));
        }
        let negotiated = negotiate_revision(entry.id, entry.revision);
        assert_eq!(
            negotiated.encode(entry.direction, &packet).unwrap(),
            bytes,
            "{}",
            entry.name
        );
        assert_eq!(negotiated.decode(entry.direction, &bytes).unwrap(), packet);
        for n in BODY..bytes.len() {
            let mut truncated = bytes[..n].to_vec();
            truncated[..4].copy_from_slice(&((n - 4) as u32).to_be_bytes());
            assert!(negotiated.decode(entry.direction, &truncated).is_err());
        }
    }
    let mut hash = Sha256::new();
    for (id, &last) in (1u16..).zip(&historical) {
        for revision in 1..=last {
            let (identity, frame) = &archive[&(id, revision)];
            hash.update(identity);
            hash.update(frame);
        }
    }
    assert_eq!(
        hex_digest(&hash.finalize()),
        "ffb87bccb354a291383605121a6082d2b834d1313d5791f9eef88803a75c073b"
    );
}

fn command(data: Data<'_>) -> Packet<'_> {
    Packet::HostCall(HostCall {
        exchange_id: u64::MAX,
        actor: None,
        permission_id: None,
        command: data,
    })
}

#[test]
fn opaque_literals_and_native_buffers_survive_nested_round_trip() {
    let n = negotiate_revision(2, 1);
    let json = r#"{"$yinz-bytes":"AA==","n":18446744073709551615,"m":-9223372036854775808,"raw":[1.00,{"base64_utf8":"literal"}]}"#;
    let packet = command(Data::Array(vec![
        Child(Data::Json(Json(json))),
        Child(Data::Bytes(Bytes(&[0, 255, 1]))),
    ]));
    let bytes = n.encode(RunnerToHost, &packet).unwrap();
    assert!(bytes.ends_with(&[1, 3, 0, 255, 1]));
    assert_eq!(n.decode(RunnerToHost, &bytes).unwrap(), packet);
    assert!(n.encode(HostToRunner, &packet).is_err());
}

#[test]
fn reject_bad_frame_envelope_direction_and_trailing_bytes() {
    let n = negotiate_revision(7, 1);
    let bytes = n.encode(HostToRunner, &Packet::Tick(call())).unwrap();
    for (i, b) in [(3, 0), (4, 2), (5, 2), (7, 255), (9, 2), (12, 3)] {
        let mut changed = bytes.clone();
        changed[i] = b;
        assert!(n.decode(HostToRunner, &changed).is_err());
    }
    assert!(n.decode(RunnerToHost, &bytes).is_err());
    let mut forged = bytes.clone();
    forged[5] = 2;
    assert!(n.decode(RunnerToHost, &forged).is_err());
    let mut extra = bytes;
    extra.push(0);
    extra[3] += 1;
    assert!(n.decode(HostToRunner, &extra).is_err());
    for i in 0..BODY {
        assert!(n.decode(HostToRunner, &extra[..i]).is_err());
    }
    assert!(n
        .decode(HostToRunner, &(v1::MAX_FRAME as u32 + 1).to_be_bytes())
        .is_err());
}

fn raw_command(data: &[u8]) -> Vec<u8> {
    let mut frame = vec![0, 0, 0, 0, 1, 2, 0, 2, 0, 1, 3, 0, 0];
    frame.extend_from_slice(data);
    let size = CODEC.checked_size(frame.len() - 4).unwrap();
    frame[..4].copy_from_slice(&size.header());
    frame
}

#[test]
fn bound_counts_lengths_depth_and_json_before_materializing() {
    let n = negotiate_revision(2, 1);
    for bytes in [
        &[9][..],
        &[0, 1, 255],
        &[0, 1, b'['],
        &[0, 2, b'1', b'2', b'3'],
        &[1, 255, 255, 255, 255, 15],
        &[1, 128, 0],
        &[2, 127, 0],
        &[3, 255, 255, 255, 255, 255],
    ] {
        assert!(n.decode(RunnerToHost, &raw_command(bytes)).is_err());
    }
    let mut many = vec![2, 129, 128, 4]; // 65,537
    many.resize(4 + 2 * (MAX_ITEMS + 1), 0);
    assert!(n.decode(RunnerToHost, &raw_command(&many)).is_err());
    let deep = [2, 1].repeat(MAX_DEPTH + 1);
    assert!(n
        .decode(RunnerToHost, &raw_command(&[deep, vec![1, 0]].concat()))
        .is_err());
    let deep_json = format!("{}{}", "[".repeat(MAX_DEPTH + 1), "]".repeat(MAX_DEPTH + 1));
    let huge = " ".repeat(MAX_JSON) + "1";
    for text in ["{", "null true", &deep_json, &huge] {
        assert!(n
            .encode(RunnerToHost, &command(Data::Json(Json(text))))
            .is_err());
        let mut data = vec![0; text.len() + 8];
        let data = ::postcard::to_slice(&Data::Json(Json(text)), &mut data).unwrap();
        assert!(n.decode(RunnerToHost, &raw_command(data)).is_err());
    }
}

#[test]
fn inclusive_payload_ceiling_excludes_only_the_prefix() {
    let n = negotiate_revision(2, 1);
    // Envelope, ten-byte grant, two absent options, bytes tag and four-byte length.
    let len = v1::MAX_FRAME - ENVELOPE_LEN - 10 - 2 - 1 - 4;
    let data = vec![0; len + 1];
    let packet = command(Data::Bytes(Bytes(&data[..len])));
    let bytes = n.encode(RunnerToHost, &packet).unwrap();
    assert_eq!(bytes.len(), v1::MAX_FRAME + 4);
    assert_eq!(n.decode(RunnerToHost, &bytes).unwrap(), packet);
    assert!(n
        .encode(RunnerToHost, &command(Data::Bytes(Bytes(&data))))
        .is_err());
}

#[test]
fn count_must_fit_before_reserving_sequence_storage() {
    for bytes in [&[2, 2, 1, 0][..], &[3, 1, 0, 1]] {
        let mut input = Reader {
            bytes,
            budget: Budget::default(),
        };
        let error = Data::read(&mut input, 0).unwrap_err();
        assert_eq!(error.to_string(), "truncated Postcard sequence");
    }
}

// Compare actual decoded fixtures with the live public enums, independently
// of both Postcard dispatch and the checked-in v1 schema.
fn variants<T: schemars::JsonSchema>() -> BTreeSet<String> {
    let schema = serde_json::to_value(schemars::schema_for!(T)).unwrap();
    let mut names = BTreeSet::new();
    for item in schema["oneOf"].as_array().unwrap() {
        if let Some(fields) = item["properties"].as_object() {
            names.extend(fields.keys().cloned());
        } else if let Some(name) = item["const"].as_str() {
            names.insert(name.into());
        } else {
            names.extend(
                item["enum"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap().to_owned()),
            );
        }
    }
    names
}

fn tag(value: &impl serde::Serialize) -> String {
    let value = serde_json::to_value(value).unwrap();
    value
        .as_str()
        .unwrap_or_else(|| value.as_object().unwrap().keys().next().unwrap())
        .to_owned()
}

#[test]
fn postcard_inventory_lifecycle_preserves_v1_fields_and_uses_only_selected_revisions() {
    let encode = |codec: &Codec, message: &v1::HostMessage| {
        if let v1::HostMessage::HostReply(reply) = message
            && let Ok(ids) = &reply.reply
        {
            // Both successful fixture replies answer GetPluginIds.
            let kind = yinz_types::data::CommandType::GetPluginIds;
            let success =
                Granted::new(kind, crate::decode_typed_reply(&kind, ids.clone()).unwrap()).unwrap();
            return codec
                .encode_success(reply.exchange_id, reply.next_id, success)
                .unwrap();
        }
        codec.encode_host(message).unwrap()
    };
    let hosts: Vec<v1::HostMessage> = serde_json::from_str(include_str!("v1/host.json")).unwrap();
    let runners: Vec<v1::RunnerMessage> =
        serde_json::from_str(include_str!("v1/runner.json")).unwrap();
    for revision in [1, 2] {
        let codec = Codec::Postcard(negotiate_revision(4, revision));
        let mut operations = BTreeSet::new();
        let mut values = BTreeSet::new();
        let mut errors = BTreeSet::new();
        // Fixtures 20 and 21 use JSON-only base64 worker ports.
        for message in &runners[1..20] {
            let frame = codec.encode_runner(message, v1::MAX_FRAME).unwrap();
            let decoded = codec.decode_runner(&frame[HEADER_LEN..]).unwrap();
            if let v1::RunnerMessage::Finished(done) = &decoded {
                if let Ok(value) = &done.value {
                    values.insert(tag(value));
                }
                if let Some(error) = &done.error_detail {
                    assert!(done.value.is_err());
                    errors.insert(tag(error));
                }
            }
            assert_eq!(
                CODEC.encode_json(&decoded).unwrap(),
                CODEC.encode_json(message).unwrap()
            );
        }
        for message in &hosts[1..] {
            let mut message = message.clone();
            if let v1::HostMessage::Call(c) = &mut message
                && let v1::Operation::Pipe(delivery) = &mut c.operation
            {
                delivery.message = v1::json!({
                    "source":{"Plugin":1}, "name":"n", "payload":"p", "args":{"k":"v"},
                    "is_private":true, "pane_id":{"Terminal":9}, "call":"ticket"
                });
            }
            let current = encode(&codec, &message);
            let id = u16::from_be_bytes([current[6], current[7]]);
            let peer = Codec::Postcard(negotiate_revision(
                id,
                revision.min(u16::from_be_bytes([current[8], current[9]])),
            ));
            let frame = encode(&peer, &message);
            let decoded = peer.decode_host(&frame[HEADER_LEN..]).unwrap();
            // Native fields and their JSON projections use identical public shapes.
            let projected: v1::HostMessage = CODEC
                .read_json(&mut CODEC.encode_json(&decoded).unwrap().as_slice())
                .unwrap();
            assert_eq!(projected, message);
            if let v1::HostMessage::Call(call) = &projected {
                let op = tag(&call.operation);
                let entry = REGISTRY.iter().find(|e| e.id == id).unwrap();
                assert_eq!(entry.name, op);
                operations.insert(op);
            }
            if frame != current {
                assert!(peer.decode_host(&current[HEADER_LEN..]).is_err());
            }
        }
        assert_eq!(operations, variants::<v1::Operation>());
        assert_eq!(values, variants::<v1::Value>());
        assert_eq!(errors, variants::<v1::ErrorDetail>());
    }
}

#[test]
fn binary_worker_ports_charge_each_phase_without_json_selection() {
    let hosts: Vec<v1::HostMessage> = serde_json::from_str(include_str!("v1/host.json")).unwrap();
    let v1::HostMessage::Initialize(init) = &hosts[2] else {
        panic!()
    };
    let mut session = v1::Session::negotiate(&v1::Hello::default(), v1::Ready::fixture()).unwrap();
    session.initialize(init).unwrap();
    let codec = Codec::Postcard(negotiate_revision(4, 2));
    let mut f = v1::Finished::success(2, v1::Value::Unit);
    f.busy = Some(false);
    f.output = "\0".repeat(40).into();
    f.diagnostics = "\0".repeat(20).into();
    f.worker_init = Some(v1::WorkerInit {
        phase: v1::Phase::Bind,
        eval: v1::Capture {
            output: f.output.clone(),
            diagnostics: f.diagnostics.clone(),
        },
    });
    let message = v1::RunnerMessage::Finished(f.clone());
    let frame = codec.encode_runner(&message, v1::MAX_FRAME).unwrap();
    let limit = frame.len() - HEADER_LEN;
    let limits = v1::PortLimits {
        frame: limit,
        display: 40,
        log: 20,
    };
    assert!(codec.encode_runner(&message, limit - 1).is_err());
    assert_eq!(codec.encode_runner(&message, limit).unwrap(), frame);
    assert!(session.clone().finish_with(&mut f.clone(), limits).is_err());
    for port in 0..4 {
        let mut invalid = f.clone();
        let eval = &mut invalid.worker_init.as_mut().unwrap().eval;
        let p = match port {
            0 => &mut eval.output,
            1 => &mut eval.diagnostics,
            2 => &mut invalid.output,
            _ => &mut invalid.diagnostics,
        };
        *p = "x".repeat(if port % 2 == 0 { 41 } else { 21 }).into();
        assert!(codec.finish(&mut session, &mut invalid, limits).is_err());
    }
    let v1::RunnerMessage::Finished(mut received) =
        codec.decode_runner(&frame[HEADER_LEN..]).unwrap()
    else {
        panic!()
    };
    codec.finish(&mut session, &mut received, limits).unwrap();
    assert_eq!(received, f);
    assert!(codec.finish(&mut session, &mut received, limits).is_err());
}

#[path = "postcard/events.rs"]
pub(crate) mod events;
#[path = "postcard/providers.rs"]
mod providers;

pub(super) fn messages(keep: impl Fn(u64, u64) -> bool) -> Result<Codec> {
    let mut ready = v1::Ready::fixture();
    ready
        .capabilities
        .extend([CAPABILITY, MESSAGE_CAPABILITY].map(String::from));
    let host = Handshake::after_ready(&ready).unwrap();
    let mut offer: v1::Json = CODEC.read_json(&mut host.offer()?.as_slice())?;
    offer["PostcardMessages"]["revisions"]
        .as_array_mut()
        .unwrap()
        .retain(|r| keep(r["id"].as_u64().unwrap(), r["revision"].as_u64().unwrap()));
    let (_, runner) = host.respond(&CODEC.encode_json(&offer)?)?;
    Ok(Codec::Postcard(runner.unwrap()))
}

pub(super) fn golden(frame: &[u8]) {
    let hex = hex_digest(frame);
    let key = (
        u16::from_be_bytes([frame[6], frame[7]]),
        u16::from_be_bytes([frame[8], frame[9]]),
    );
    let index = MESSAGES
        .binary_search_by_key(&key, |e| (e.id, e.revision))
        .unwrap();
    assert_eq!(
        hex,
        include_str!("postcard/messages.hex")
            .lines()
            .nth(index)
            .unwrap(),
        "{key:?}"
    );
}

#[test]
fn postcard_inventory_messages_transcript() -> Result<()> {
    let mut lines = include_str!("postcard/transcript.jsonl").lines();
    let hello = lines.next().unwrap();
    let v1::RunnerMessage::Ready(mut ready) = serde_json::from_str(lines.next().unwrap())? else {
        panic!()
    };
    ready.capabilities.push(MESSAGE_CAPABILITY.into());
    let host = Handshake::after_ready(&ready).unwrap();
    let offer = host.offer()?;
    let (response, runner) = host.respond(&offer)?;
    let host = host.accept(&response)?.unwrap();
    assert_eq!(
        host.entries().map(|e| e.id).collect::<Vec<_>>(),
        runner.unwrap().entries().map(|e| e.id).collect::<Vec<_>>()
    );
    let mut transcript = include_str!("postcard/messages.jsonl").lines();
    assert_eq!(transcript.next(), Some(hello));
    assert_eq!(
        transcript.next().unwrap(),
        serde_json::to_string(&v1::RunnerMessage::Ready(ready))?
    );
    for frame in [offer, response] {
        assert_eq!(transcript.next().unwrap().as_bytes(), &frame[4..]);
    }
    assert!(transcript.next().is_none());
    let frames = include_str!("postcard/messages.hex");
    assert_eq!(frames.lines().count(), MESSAGES.len());
    let mut archive = Sha256::new();
    // Append later revisions without changing this historical set.
    let added = [(160, 2), (360, 2), (1170, 2), (2170, 2), (2171, 2)];
    for (e, hex) in MESSAGES.iter().zip(frames.lines()) {
        if added.contains(&(e.id, e.revision)) {
            continue;
        }
        archive.update(e.identity.as_bytes());
        for i in (0..hex.len()).step_by(2) {
            archive.update([u8::from_str_radix(&hex[i..i + 2], 16)?]);
        }
    }
    assert_eq!(
        hex_digest(&archive.finalize()),
        "1660010b3a45cf948cf7bbc44afc46c853a6741ecae5a7a4df113606155fa26f"
    );
    let codec = Codec::Postcard(host);
    for value in [
        Ok(v1::Value::Unit),
        Ok(v1::Value::Frame("hello".into())),
        Ok(v1::Value::Unchanged),
        Ok(v1::Value::Status(v1::Status { finished: true })),
        Ok(v1::Value::Pane(true.into())),
        Ok(v1::Value::WorkerNames(vec!["echo".into()])),
        Err("failed".into()),
    ] {
        let mut f = v1::Finished::success(3, v1::Value::Unit);
        f.value = value;
        let m = v1::RunnerMessage::Finished(f);
        let frame = codec.encode_runner(&m, v1::MAX_FRAME)?;
        golden(&frame);
        assert_eq!(codec.decode_runner(&frame[4..])?, m);
    }
    Ok(())
}
