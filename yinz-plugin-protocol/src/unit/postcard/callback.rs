use super::*;
use crate::v1::{self, json, Json as Value};

fn session(worker: bool) -> v1::Session {
    let mut s = v1::Session::negotiate(&v1::Hello::default(), v1::Ready::fixture()).unwrap();
    let msgs: Vec<v1::HostMessage> = serde_json::from_str(include_str!("../v1/host.json")).unwrap();
    let v1::HostMessage::Initialize(init) = &msgs[if worker { 2 } else { 1 }] else {
        panic!()
    };
    s.initialize(init).unwrap();
    s
}

#[test]
fn postcard_near_limit_completions_follow_update_and_event_revisions() -> Result<()> {
    let mut ready = v1::Ready::fixture();
    ready.capabilities.push(CAPABILITY.into());
    let handshake = Handshake::after_ready(&ready).unwrap();
    let control = v1::FrameCodec::new(MAX_CONTROL);
    // The revision 2 failures fit by 10 and 19 bytes respectively.
    // Either revision 1 wrapper adds 21 bytes.
    let context = |remaining| {
        json!({
            "k": "x".repeat(MAX_JSON - remaining),
            "yinz.sdk.request": "yinz.sdk:22:1"
        })
    };
    let commands = [
        json!({"RunCommand": [["/usr/bin/true"], {}, "/", context(135), null, null]}),
        json!({"WebRequest": ["http://a/", "Get", {}, {"$yinz-bytes":""}, context(130), null, null]}),
    ];
    for (legacy_id, legacy_worker) in [(6, false), (20, true)] {
        // Leave the other delivery at revision 2 in the same selection.
        let mut offer: Value = control.read_json(&mut handshake.offer()?.as_slice())?;
        offer["PostcardOffer"]["revisions"]
            .as_array_mut()
            .unwrap()
            .retain(|r| r["id"] != legacy_id || r["revision"] == 1);
        let (_, selection) = handshake.respond(&control.encode_json(&offer)?)?;
        let codec = Codec::Postcard(selection.unwrap());
        for command in &commands {
            let command = crate::decode_command(command.clone())?;
            codec.admit(&session(!legacy_worker), &command)?;
            let error = codec.admit(&session(legacy_worker), &command).unwrap_err();
            assert!(error.to_string().contains("completion budget"));
        }
    }
    Ok(())
}

fn peer(keep: impl Fn(u64, u64) -> bool) -> Codec {
    let mut ready = v1::Ready::fixture();
    ready.capabilities.push(CAPABILITY.into());
    let handshake = Handshake::after_ready(&ready).unwrap();
    let control = FrameCodec::new(MAX_CONTROL);
    let mut offer: Value = control
        .read_json(&mut handshake.offer().unwrap().as_slice())
        .unwrap();
    offer["PostcardOffer"]["revisions"]
        .as_array_mut()
        .unwrap()
        .retain(|r| keep(r["id"].as_u64().unwrap(), r["revision"].as_u64().unwrap()));
    let (_, selection) = handshake
        .respond(&control.encode_json(&offer).unwrap())
        .unwrap();
    Codec::Postcard(selection.unwrap())
}

fn request(command: PluginCommand) -> v1::HostCall<Request> {
    v1::HostCall {
        exchange_id: 3,
        actor: Some(None),
        permission_id: None,
        command: command.into(),
    }
}

#[test]
fn host_call_uses_native_model_on_json_and_both_postcard_revisions() -> Result<()> {
    let session = session(false);
    for codec in [Codec::Json, peer(|_, rev| rev == 1), peer(|_, _| true)] {
        let command = PluginCommand::GetPluginAliasConfiguration("$yinz-bytes".into());
        crate::encode::REJECT_PROJECTION.set(true);
        let (sent, frame) =
            codec.prepare_callback(&session, request(command.clone()), v::MAX_FRAME)?;
        crate::encode::REJECT_PROJECTION.set(false);
        let Response::HostCall(call) = codec.decode_response(&frame[HEADER_LEN..])? else {
            panic!()
        };
        assert_eq!(call.actor, Some(None));
        assert_eq!(codec.pending(&session, call.command).decode()?, command);
        let kind = CommandType::from(&command);
        let success = || TypedReply::StringMap([("$yinz-bytes".into(), "%%%".into())].into());
        let frame = codec.encode_success(3, 4, Granted::new(kind, success())?)?;
        let receive = || {
            codec
                .decode_answer(&frame[HEADER_LEN..], &sent.command)
                .unwrap()
                .reply
                .unwrap()
        };
        assert_eq!(receive().typed(kind)?, success());
        assert_eq!(receive().raw()?, json!({"$yinz-bytes":"%%%"}));
        let denial = codec.encode_denial(3, 4, "permission pending".into())?;
        let reply = codec.decode_answer(&denial[HEADER_LEN..], &sent.command)?;
        assert_eq!(reply.reply.err().as_deref(), Some("permission pending"));
    }
    Ok(())
}

#[test]
fn raw_reply_preserves_nested_literal_keys_and_values() -> Result<()> {
    let value = json!([{"$serde_json::private::RawValue":"literal", "other":42},
        {"nested":[{"$serde_json::private::RawValue":"{\"changed\":true}"}]},
        {"$yinz-bytes":"%%%"}, null, false, u64::MAX, i64::MIN, -1.5]);
    for codec in [Codec::Json, peer(|_, rev| rev == 1), peer(|_, _| true)] {
        let model = Model::Legacy(());
        let frame = codec.answer(3, 4, model.clone(), Ok(&value))?;
        let payload = &frame[HEADER_LEN..];
        let answer = codec.decode_answer(payload, &model)?;
        assert_eq!(answer.reply.unwrap().raw()?, value);
        let v1::HostMessage::HostReply(reply) = codec.decode_host(payload)? else {
            panic!()
        };
        assert_eq!(reply.reply.unwrap(), value);
    }
    Ok(())
}

#[test]
fn scripted_host_reply_requires_a_bound_success_only_on_revision_two() -> Result<()> {
    let generic = |reply| {
        v1::HostMessage::HostReply(v1::HostReply {
            exchange_id: 3,
            next_id: 4,
            reply,
        })
    };
    for codec in [Codec::Json, peer(|_, rev| rev == 1), peer(|_, _| true)] {
        let unbound = codec.encode_host(&generic(Ok(Value::Null)));
        let unit = Granted::new(CommandType::Subscribe, TypedReply::Unit(()))?;
        let frame = codec.encode_success(3, 4, unit)?;
        if matches!(&codec, Codec::Postcard(n) if n.has(3, 2)) {
            assert!(unbound.unwrap_err().to_string().contains("encode_success"));
        } else {
            assert_eq!(unbound?, frame);
        }
        let answer = codec.decode_answer(&frame[HEADER_LEN..], &Model::Unit(()))?;
        assert_eq!(
            answer.reply.unwrap().typed(CommandType::Subscribe)?,
            TypedReply::Unit(())
        );
        let denial = codec.encode_host(&generic(Err("denied".into())))?;
        let answer = codec.decode_answer(&denial[HEADER_LEN..], &Model::Unit(()))?;
        assert_eq!(answer.reply.err().as_deref(), Some("denied"));
    }
    Ok(())
}

#[test]
fn host_call_refuses_unknown_commands_events_and_wrong_models_before_dispatch() -> Result<()> {
    let codec = peer(|_, _| true);
    let Codec::Postcard(n) = &codec else { panic!() };
    let session = session(false);
    for (model, body) in [
        (Model::Legacy(()), r#""Unknown""#),
        (
            Model::Unit(()),
            r#"{"Subscribe":["InputReceived","Unknown"]}"#,
        ),
        (Model::String(()), r#"{"Subscribe":["InputReceived"]}"#),
        (Model::Legacy(()), r#""GetYinzVersion""#),
    ] {
        let frame = n.callback(3, None, None, &model, body)?;
        let Response::HostCall(call) = codec.decode_response(&frame[HEADER_LEN..])? else {
            panic!()
        };
        assert!(codec.pending(&session, call.command).decode().is_err());
    }
    let wrong = Granted::new(CommandType::GetYinzVersion, TypedReply::String("v".into()))?;
    let frame = codec.encode_success(3, 4, wrong)?;
    assert!(codec
        .decode_answer(&frame[HEADER_LEN..], &Model::PluginIds(()))
        .is_err());
    assert!(Granted::new(CommandType::GetPluginIds, TypedReply::Unit(())).is_err());
    Ok(())
}

#[test]
fn host_call_requires_matching_revisions_and_available_completion_paths() {
    for id in [2, 3] {
        let codec = peer(|key, rev| key != id || rev == 1);
        let call = request(PluginCommand::GetPluginIds);
        assert!(codec
            .prepare_callback(&session(false), call, v::MAX_FRAME)
            .is_err());
    }
    let codec = peer(|id, _| !matches!(id, 14 | 15 | 19 | 20));
    for command in [
        PluginCommand::SetCommands(vec![]),
        PluginCommand::PostMessageTo(yinz_types::data::PluginMessage::new_to_worker(
            "w", "n", "p",
        )),
        PluginCommand::CommandPalette(yinz_types::command_palette::Command::Unregister {
            registration: "r".into(),
        }),
    ] {
        assert!(codec
            .prepare_callback(&session(false), request(command), v::MAX_FRAME)
            .is_err());
    }
    let worker = session(true);
    for command in [
        PluginCommand::Subscribe(Default::default()),
        PluginCommand::CallCommand {
            id: "a".into(),
            name: "n".into(),
            payload: None,
        },
    ] {
        assert!(codec
            .prepare_callback(&worker, request(command), v::MAX_FRAME)
            .is_err());
    }
}
