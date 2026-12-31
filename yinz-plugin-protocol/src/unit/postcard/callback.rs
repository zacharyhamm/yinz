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
        // The other role can fit the JSON body alone or use native pairs.
        for revision in [2, 3, 4, 5] {
            let codec = peer(|id, rev| {
                if id == legacy_id {
                    rev == 1
                } else {
                    rev <= revision
                }
            });
            for command in &commands {
                let command = crate::decode_command(command.clone())?;
                codec.admit(&session(!legacy_worker), &command)?;
                let error = codec.admit(&session(legacy_worker), &command).unwrap_err();
                assert!(error.to_string().contains("completion budget"));
            }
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
fn host_call_uses_native_model_on_json_and_all_postcard_revisions() -> Result<()> {
    let session = session(false);
    for codec in [
        Codec::Json,
        peer(|_, rev| rev == 1),
        peer(|_, rev| rev <= 2),
        peer(|_, _| true),
    ] {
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
    for codec in [
        Codec::Json,
        peer(|_, rev| rev == 1),
        peer(|_, rev| rev <= 2),
        peer(|_, _| true),
    ] {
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
fn scripted_host_reply_requires_a_bound_success_on_bound_revisions() -> Result<()> {
    let generic = |reply| {
        v1::HostMessage::HostReply(v1::HostReply {
            exchange_id: 3,
            next_id: 4,
            reply,
        })
    };
    for codec in [
        Codec::Json,
        peer(|_, rev| rev == 1),
        peer(|_, rev| rev <= 2),
        peer(|_, _| true),
    ] {
        let unbound = codec.encode_host(&generic(Ok(Value::Null)));
        let unit = Granted::new(CommandType::Subscribe, TypedReply::Unit(()))?;
        let frame = codec.encode_success(3, 4, unit)?;
        if matches!(&codec, Codec::Postcard(n) if !n.has(3, 1)) {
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
        // A missing callback pair does not disable the independent Finished path.
        let runners: Vec<v::RunnerMessage> =
            serde_json::from_str(include_str!("../v1/runner.json")).unwrap();
        let finished = runners
            .iter()
            .find(|m| matches!(m, v::RunnerMessage::Finished(_)))
            .unwrap();
        let bytes = codec.encode_runner(finished, v::MAX_FRAME).unwrap();
        assert!(matches!(
            codec.decode_response(&bytes[HEADER_LEN..]),
            Ok(Response::Finished(_))
        ));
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

fn configuration_pairs() -> Vec<(PluginCommand, Value)> {
    use yinz_types::{
        data::{
            ContextMenuItem, ExpectedBindings, InputLayer, InputMode, LayerBinding, LayoutInfo,
            ModeInfo,
        },
        input::actions::Action,
        internal_ids::{ContextMenuRequestId, TabId},
    };
    use PluginCommand as C;
    let layout = LayoutInfo::File("work".into(), Default::default());
    let snapshot = json!({
        "revision":"7","catalog":[],"saved":[{"name":"x","arguments":[{"$yinz-bytes":"raw"}],
            "properties":{},"children":[{"name":"child","arguments":[],"properties":{},"children":[]}]}],
        "clients":{},"overrides":[],"notice":"","actions":[],"action_properties":{"a":{"n":1.25}},
        "action_children":{},"sections":[],"section_timing":{},"templates":{}
    });
    let edit = serde_json::from_value(json!({
        "revision":"7","destination":"session","patches":[{"path":["x"],"node":{"name":"x"}}]
    }))
    .unwrap();
    let key = || "Ctrl a".parse().unwrap();
    let bytes = Action::SkipConfirm {
        action: Box::new(Action::SearchInput {
            input: vec![255, 0, 128],
        }),
    };
    let actions = vec![Action::Copy, bytes.clone(), Action::OpenSessions];
    let rebind = || vec![(InputMode::Locked, key(), actions.clone())];
    let expected = ExpectedBindings::from(&ModeInfo {
        keybinds: vec![(InputMode::Locked, vec![(key(), actions.clone())])],
        ..Default::default()
    });
    let context = || [("key".into(), "value".into())].into();
    vec![
        (
            C::InspectConfiguration(Some("light".into())),
            snapshot.clone(),
        ),
        (C::EditConfiguration(edit), snapshot),
        (C::NewTabsWithLayout("layout".into()), json!([2, 1])),
        (
            C::DumpSessionLayout {
                tab_index: Some(TabId::new(3)),
            },
            json!({"layout":"layout","metadata":null}),
        ),
        (C::NewTabsWithLayoutInfo(layout.clone()), json!([7])),
        (C::Reconfigure("mode".into(), false), Value::Null),
        (
            C::RebindKeys {
                keys_to_rebind: rebind(),
                keys_to_unbind: vec![],
                write_config_to_disk: true,
            },
            Value::Null,
        ),
        (
            C::RebindKeysGuarded {
                keys_to_rebind: rebind(),
                keys_to_unbind: vec![(InputMode::Normal, key())],
                write_config_to_disk: false,
                expected: Box::new(expected),
            },
            json!({"Conflict":{"reason":"changed"}}),
        ),
        (
            C::SetInputLayer {
                layer: Some(InputLayer {
                    bindings: vec![LayerBinding {
                        keys: vec![key(), key()],
                        actions: actions.clone(),
                    }],
                    swallow_unmatched: true,
                }),
            },
            Value::Null,
        ),
        (
            C::RegisterDefaultKeybindings("bindings".into()),
            Value::Null,
        ),
        (C::RunAction(bytes, context()), Value::Null),
        (
            C::OverrideLayout(layout, true, false, true, context()),
            Value::Null,
        ),
        (
            C::SaveLayout {
                layout_name: "a".into(),
                layout_kdl: "layout".into(),
                overwrite: true,
            },
            json!(true),
        ),
        (
            C::DeleteLayout {
                layout_name: "a".into(),
            },
            json!(false),
        ),
        (
            C::RenameLayout {
                old_layout_name: "a".into(),
                new_layout_name: "b".into(),
            },
            json!(true),
        ),
        (
            C::EditLayout {
                layout_name: "b".into(),
                context: context(),
            },
            json!(true),
        ),
        (C::GenerateRandomName, json!("name")),
        (C::DumpLayout("b".into()), json!("layout")),
        (
            C::ParseLayout("layout".into()),
            json!({"tabs":[],"creation_time":"","update_time":""}),
        ),
        (C::GetLayoutDir, json!("/layouts")),
        (
            C::SetContextMenu {
                request_id: ContextMenuRequestId::new(42),
                items: vec![ContextMenuItem::new("items", actions)],
            },
            Value::Null,
        ),
        (C::GetConfigurationRevision, json!("7")),
    ]
}

#[test]
fn configuration_commands_bind_typed_and_raw_successes_across_revisions() -> Result<()> {
    let session = session(false);
    let pairs = configuration_pairs();
    assert_eq!(pairs.len(), 22);
    for codec in [
        Codec::Json,
        peer(|_, r| r == 1),
        peer(|_, r| r <= 2),
        peer(|_, r| r <= 3),
        peer(|_, _| true),
    ] {
        let native = matches!(&codec, Codec::Postcard(n) if n.has(2, 3) || n.has(2, 4));
        for (command, value) in &pairs {
            let kind = CommandType::from(command);
            let raw = crate::encode_command(command.clone())?;
            for source in [Request::from(command.clone()), Request::Raw(raw.clone())] {
                let request = v::HostCall {
                    command: source,
                    ..request(command.clone())
                };
                let (sent, frame) = codec.prepare_callback(&session, request, v::MAX_FRAME)?;
                if native {
                    assert!(matches!(sent.command, ExpectedReply::Configuration(k) if k == kind));
                    let name = kind.to_string();
                    assert!(!frame.windows(name.len()).any(|w| w == name.as_bytes()));
                }
                let Response::HostCall(call) = codec.decode_response(&frame[HEADER_LEN..])? else {
                    panic!()
                };
                assert_eq!(
                    codec.pending(&session, call.command).decode()?,
                    *command,
                    "{kind}"
                );
                let reply = || crate::decode_typed_reply(&kind, value.clone());
                let answer = codec.encode_success(3, 4, Granted::new(kind, reply()?)?)?;
                let receive = || {
                    codec
                        .decode_answer(&answer[HEADER_LEN..], &sent.command)
                        .map(|r| r.reply.unwrap())
                };
                assert_eq!(receive()?.typed(kind)?, reply()?);
                assert_eq!(receive()?.raw()?, *value);
                if native {
                    assert!(codec
                        .decode_answer(&answer[HEADER_LEN..], &Model::Legacy(()))
                        .is_err());
                    let wrong = codec.encode_success(
                        3,
                        4,
                        Granted::new(CommandType::Subscribe, TypedReply::Unit(()))?,
                    )?;
                    assert!(codec
                        .decode_answer(&wrong[HEADER_LEN..], &sent.command)
                        .is_err());
                }
            }
        }
    }
    Ok(())
}

#[test]
fn malformed_actions_and_unsafe_downgrades_never_reach_effects() -> Result<()> {
    use yinz_types::input::actions::Action;
    let session = session(false);
    let codec = peer(|_, _| true);
    let Codec::Postcard(n) = &codec else { panic!() };
    let run = |action| PluginCommand::RunAction(action, Default::default());
    let mut deep = Action::OpenSessions;
    for _ in 0..MAX_DEPTH {
        deep = Action::SkipConfirm {
            action: Box::new(deep),
        };
    }
    let mut raw = request(run(deep.clone()));
    let mut nested = json!("OpenSessions");
    for _ in 0..MAX_DEPTH {
        nested = json!({"SkipConfirm":{"action":nested}});
    }
    raw.command = Request::Raw(json!({"RunAction":[nested,{}]}));
    assert!(codec.prepare_callback(&session, raw, v::MAX_FRAME).is_err());
    assert!(codec
        .prepare_callback(&session, request(run(deep)), v::MAX_FRAME)
        .is_err());
    for rev in [1, 2] {
        let old = peer(|id, r| !matches!(id, 2 | 3) || r == rev);
        let mut deep = Action::Copy;
        for _ in 0..MAX_DEPTH {
            deep = Action::SkipConfirm {
                action: Box::new(deep),
            };
        }
        assert!(old
            .prepare_callback(&session, request(run(deep)), v::MAX_FRAME)
            .is_err());
    }
    let mut bad = request(run(Action::Copy));
    bad.command = Request::Raw(json!({"RunAction":[{"SkipConfirm":{"action":"Future"}},{}]}));
    assert!(codec.prepare_callback(&session, bad, v::MAX_FRAME).is_err());

    // Simulate a hostile runner bypassing both SDK entry points.
    let mut effects = 0;
    let mut dispatch = |frame: &[u8]| -> Result<()> {
        let Response::HostCall(call) = codec.decode_response(&frame[HEADER_LEN..])? else {
            panic!()
        };
        let _command = codec.pending(&session, call.command).decode()?;
        effects += 1;
        Ok(())
    };
    let (_, mut frame) =
        codec.prepare_callback(&session, request(run(Action::Copy)), v::MAX_FRAME)?;
    assert!(frame.ends_with(&[0x18, 0]));
    let tag = frame.len() - 2;
    frame[tag] = 0;
    assert!(dispatch(&frame).is_err());
    frame.splice(tag..=tag, [0x94, 1].repeat(MAX_DEPTH));
    assert!(dispatch(&frame).is_err());
    for text in [
        r#"{"RunAction":["Copy",{}]}"#,
        r#"{"RunAction":["Future",{}]}"#,
    ] {
        let frame = n.callback(3, None, None, &Model::Legacy(()), text)?;
        assert!(dispatch(&frame).is_err());
    }
    assert_eq!(effects, 0);

    let (action, _) = crate::event_tests::projected_actions().remove(0);
    let command = run(action);
    for rev in [1, 2] {
        let old = peer(|id, r| !matches!(id, 2 | 3) || r == rev);
        assert!(old
            .prepare_callback(&session, request(command.clone()), v::MAX_FRAME)
            .is_err());
    }
    let (_, frame) = codec.prepare_callback(&session, request(command.clone()), v::MAX_FRAME)?;
    let Response::HostCall(call) = codec.decode_response(&frame[HEADER_LEN..])? else {
        panic!()
    };
    assert_eq!(codec.pending(&session, call.command).decode()?, command);
    Ok(())
}

#[test]
fn mixed_revisions_require_a_deliverable_action_completion_even_for_raw_calls() -> Result<()> {
    use yinz_types::input::actions::Action;
    for worker in [false, true] {
        let session = session(worker);
        let event_id = if worker { 20 } else { 6 };
        let codec = peer(|id, rev| id != event_id || rev == 4);
        let command = PluginCommand::RunAction(
            Action::SearchInput {
                input: vec![128; MAX_ITEMS + 1],
            },
            Default::default(),
        );
        let mut raw = request(command.clone());
        raw.command = Request::Raw(crate::encode_command(command.clone())?);
        assert!(codec.prepare_callback(&session, raw, v::MAX_FRAME).is_err());
        assert!(codec
            .prepare_callback(&session, request(command.clone()), v::MAX_FRAME)
            .is_err());
        let (_, frame) =
            peer(|_, _| true).prepare_callback(&session, request(command), v::MAX_FRAME)?;
        let Response::HostCall(call) = codec.decode_response(&frame[HEADER_LEN..])? else {
            panic!()
        };
        assert!(codec.pending(&session, call.command).decode().is_err());
    }
    Ok(())
}

fn callback_request(command: &PluginCommand, raw: bool) -> Result<v::HostCall<Request>> {
    let mut call = request(command.clone());
    if raw {
        call.command = Request::Raw(crate::encode_command(command.clone())?);
    }
    Ok(call)
}

#[test]
fn repeated_action_context_is_bounded_before_origin_population() -> Result<()> {
    use strum::IntoEnumIterator;
    use yinz_types::{
        data::OriginatingPlugin,
        internal_ids::{ClientId, PluginId},
    };
    let run = Action::Run {
        command: Default::default(),
        near_current_pane: false,
        no_focus: false,
    };
    let mut tab = Action::iter()
        .find(|a| matches!(a, Action::NewTab { .. }))
        .unwrap();
    let Action::NewTab { initial_panes, .. } = &mut tab else {
        unreachable!()
    };
    *initial_panes = Some(vec![CommandOrPlugin::Command(Default::default()); 4]);
    let pairs = |n| {
        (0..n)
            .map(|i| (i.to_string(), String::new()))
            .collect::<BTreeMap<_, _>>()
    };
    let value = |n| BTreeMap::from([("key".into(), "x".repeat(n))]);
    for (worker, revision) in [(false, 4), (true, 5)] {
        let session = session(worker);
        // Negotiate the other role at the opposite revision.
        let codec = peer(|id, rev| match id {
            6 => rev == 4,
            20 => rev == 5,
            _ => true,
        });
        let Codec::Postcard(n) = &codec else {
            unreachable!()
        };
        let cases = if revision == 4 {
            [
                (&run, value(2_200_000), value(MAX_JSON / 2 - 512)),
                (&tab, value(850_000), value(MAX_JSON / 5 - 512)),
            ]
        } else {
            [
                (&run, pairs(33_000), pairs(MAX_ITEMS / 2)),
                (&tab, pairs(13_200), pairs((MAX_ITEMS - 4) / 5)),
            ]
        };
        for (action, large, fits) in cases {
            let rejected = PluginCommand::RunAction(action.clone(), large);
            // Bypass preparation to verify the host independently refuses it.
            let frame = n.typed_call(3, None, None, &rejected)?;
            let Response::HostCall(call) = codec.decode_response(&frame[HEADER_LEN..])? else {
                panic!()
            };
            assert!(codec.pending(&session, call.command).decode().is_err());
            let accepted = PluginCommand::RunAction(action.clone(), fits);
            for raw in [false, true] {
                let call = callback_request(&rejected, raw)?;
                assert!(codec
                    .prepare_callback(&session, call, v::MAX_FRAME)
                    .is_err());
                let (_, frame) = codec.prepare_callback(
                    &session,
                    callback_request(&accepted, raw)?,
                    v::MAX_FRAME,
                )?;
                let Response::HostCall(call) = codec.decode_response(&frame[HEADER_LEN..])? else {
                    panic!()
                };
                let pending = codec.pending(&session, call.command);
                let completion = pending.action_completion();
                let PluginCommand::RunAction(mut action, context) = pending.decode()? else {
                    panic!()
                };
                action.populate_originating_plugin(OriginatingPlugin::new(
                    PluginId::new(1),
                    ClientId::new(2),
                    context.clone(),
                ));
                completion.check(&action, &context, &[])?;
            }
        }
    }
    Ok(())
}

#[test]
fn legacy_action_completion_reserves_the_largest_pane_id() -> Result<()> {
    let codec = peer(|id, rev| id != 6 || rev == 4);
    let context = |n| BTreeMap::from([("key".into(), "x".repeat(n))]);
    let pane = PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(u32::MAX));
    let event = Event::ActionComplete(Action::Copy, Some(pane), context(0));
    let room = MAX_JSON - serde_json::to_vec(&crate::encode_event(&event)?)?.len();
    let check = |n| {
        ActionCompletion {
            codec: &codec,
            worker: false,
        }
        .check(&Action::Copy, &context(n), &[])
    };
    check(room)?;
    assert!(check(room + 1).is_err());
    Ok(())
}

#[test]
fn recursive_tiled_layouts_and_configuration_children_are_bounded() -> Result<()> {
    use strum::IntoEnumIterator;
    use yinz_types::{
        configuration::Node,
        input::{actions::Action, layout::TiledPaneLayout},
    };
    let session = session(false);
    let codec = peer(|_, _| true);
    let mut layout = TiledPaneLayout::default();
    for _ in 1..MAX_DEPTH {
        layout = TiledPaneLayout {
            children: vec![layout],
            ..Default::default()
        };
    }
    let run = |layout| {
        let mut action = Action::iter()
            .find(|a| matches!(a, Action::NewTab { .. }))
            .unwrap();
        let Action::NewTab { tiled_layout, .. } = &mut action else {
            unreachable!()
        };
        *tiled_layout = Some(layout);
        PluginCommand::RunAction(action, Default::default())
    };
    let command = run(layout.clone());
    let too_deep = run(TiledPaneLayout {
        children: vec![layout],
        ..Default::default()
    });
    for peer in [&codec, &Codec::Json] {
        for raw in [false, true] {
            let receive = |command| -> Result<PluginCommand> {
                let call = callback_request(command, raw)?;
                let (_, frame) = peer.prepare_callback(&session, call, v::MAX_FRAME)?;
                let Response::HostCall(call) = peer.decode_response(&frame[HEADER_LEN..])? else {
                    panic!()
                };
                peer.pending(&session, call.command).decode()
            };
            assert_eq!(receive(&command)?, command);
            assert!(receive(&too_deep).is_err());
        }
    }
    let mut excessive = Value::Null;
    for _ in 0..128 {
        excessive = Value::Array(vec![excessive]);
    }
    assert!(check_raw_depth(&excessive).is_err());

    let node = |children| Node {
        name: "n".into(),
        arguments: vec![],
        properties: Default::default(),
        children,
    };
    let mut root = node(vec![]);
    for _ in 0..MAX_DEPTH {
        root = node(vec![root]);
    }
    let mut edit = configuration_pairs().remove(1).0;
    let PluginCommand::EditConfiguration(config) = &mut edit else {
        panic!()
    };
    config.patches[0].node = Some(root);
    assert!(codec
        .prepare_callback(&session, request(edit), v::MAX_FRAME)
        .is_err());
    Ok(())
}

#[path = "controls.rs"]
mod controls;
#[path = "callback/services.rs"]
mod services;

#[test]
fn postcard_inventory_command_families_and_granted_results() -> Result<()> {
    use std::collections::HashSet;
    use strum::IntoEnumIterator;

    let session = session(false);
    let binary = peer(|_, _| true);
    let individual = crate::postcard::tests::messages(|_, _| true)?;
    let first = crate::postcard::tests::messages(|_, revision| revision == 1)?;
    let sample = |kind| {
        let mut reply = crate::schema_tests::replies::sample(kind);
        if let TypedReply::Configuration(snapshot) = &mut reply {
            snapshot.catalog[0].range = Some([-1.25, 7.5]);
        }
        reply
    };
    let mut seen = HashSet::new();
    let mut check = |command: PluginCommand, family: fn(CommandType) -> bool| -> Result<()> {
        let kind = CommandType::from(&command);
        assert!(seen.insert(kind), "duplicate {kind}");
        assert!(family(kind), "wrong family for {kind}");
        let matches = [
            direct(kind),
            ConfigCommand::supports(kind),
            Control::covers(kind),
            ServiceCommand::supports(kind),
        ];
        assert_eq!(matches.iter().filter(|&&b| b).count(), 1, "{kind}");
        let wrong = if reply_model(&kind) == ReplyModel::Unit {
            TypedReply::Boolean(true)
        } else {
            TypedReply::Unit(())
        };
        assert!(Granted::new(kind, wrong).is_err(), "{kind}");
        let expected = crate::encode_host_reply(&kind, sample(kind))?;
        // Freeze the earlier revision of the messages that have a later one.
        let revised = (reply_model(&kind) == ReplyModel::AgentProviders).then_some(&first);
        for codec in [&Codec::Json, &binary, &individual]
            .into_iter()
            .chain(revised)
        {
            for raw in [false, true] {
                let (sent, bytes) = codec
                    .prepare_callback(&session, callback_request(&command, raw)?, v::MAX_FRAME)
                    .with_context(|| kind.to_string())?;
                if matches!(codec, Codec::Postcard(_)) {
                    assert!(
                        !matches!(sent.command, ExpectedReply::Previous(Model::Legacy(()))),
                        "{kind}"
                    );
                }
                let record = matches!(sent.command, ExpectedReply::Individual(_)) && !raw;
                // A request names its reply revision, so the frozen frame of an unrevised
                // request belongs to the earlier selection.
                let unrevised = kind == CommandType::GetAgentProviders;
                if record && (!unrevised || std::ptr::eq(codec, &first)) {
                    crate::postcard::tests::golden(&bytes);
                }
                let Response::HostCall(call) = codec.decode_response(&bytes[HEADER_LEN..])? else {
                    panic!("{kind}")
                };
                assert_eq!(
                    codec.pending(&session, call.command).decode()?,
                    command,
                    "{kind}"
                );
                let frame = codec.encode_success(3, 4, Granted::new(kind, sample(kind))?)?;
                if record {
                    crate::postcard::tests::golden(&frame);
                }
                let reply = codec.decode_answer(&frame[HEADER_LEN..], &sent.command)?;
                assert_eq!((reply.exchange_id, reply.next_id), (3, 4));
                let success = reply.reply.unwrap();
                if raw {
                    assert_eq!(success.raw()?, expected, "{kind}");
                } else {
                    assert_eq!(success.typed(kind)?, sample(kind), "{kind}");
                }
                let denied = codec.encode_denial_for(Some(kind), 3, 4, "denied".into())?;
                if record {
                    crate::postcard::tests::golden(&denied);
                }
                let reply = codec.decode_answer(&denied[HEADER_LEN..], &sent.command)?;
                assert_eq!((reply.exchange_id, reply.next_id), (3, 4));
                assert_eq!(reply.reply.err().as_deref(), Some("denied"), "{kind}");
            }
        }
        Ok(())
    };
    for line in include_str!("direct.jsonl").lines() {
        check(
            crate::decode_command(v::literal::parse(line)?).with_context(|| line)?,
            direct,
        )
        .with_context(|| line)?;
    }
    for line in include_str!("controls.jsonl").lines() {
        check(
            crate::decode_command(v::literal::parse(line)?)?,
            Control::covers,
        )
        .with_context(|| line)?;
    }
    for (command, _) in configuration_pairs() {
        check(command, ConfigCommand::supports)?;
    }
    for (input, _) in services::pairs() {
        // Only Request returns a PickRequest. The other subcommands are
        // acknowledged with null in the dedicated service fixtures.
        if input.get("Pick").is_some_and(|pick| pick != "Request") {
            continue;
        }
        check(
            crate::decode_command(input.clone())?,
            ServiceCommand::supports,
        )
        .with_context(|| input.to_string())?;
    }
    for kind in CommandType::iter() {
        assert!(seen.contains(&kind), "missing Postcard command {kind}");
    }
    Ok(())
}

#[test]
fn postcard_inventory_individual_callback_checks_all_paths_before_effects() -> Result<()> {
    use crate::postcard::tests::messages;
    let full = messages(|_, _| true)?;
    let parent = session(false);
    let worker = session(true);
    let version = PluginCommand::GetYinzVersion;
    let (sent, frame) = full.prepare_callback(&parent, request(version.clone()), v::MAX_FRAME)?;
    assert!(matches!(
        sent.command,
        ExpectedReply::Individual(CommandType::GetYinzVersion)
    ));
    // The unit request body contains no JSON name or generic Model tag.
    assert_eq!(&frame[10..], &[3, 1, 0, 0, 222, 15, 1, 198, 23, 1, 0, 0, 1]);
    for id in [1014, 2014, 3014] {
        let limited = messages(|key, _| key != id)?;
        for raw in [true, false] {
            assert!(limited
                .prepare_callback(&parent, callback_request(&version, raw)?, v::MAX_FRAME)
                .is_err());
        }
        assert!(limited.decode_response(&frame[4..]).is_err());
        limited.prepare_callback(&parent, request(PluginCommand::GetPluginIds), v::MAX_FRAME)?;
    }
    // Swap the request, its success or its error to another selected ID, or
    // claim another revision. All are rejected before returning a pending call.
    for offset in [7, 14, 16, 17, 19, 22] {
        let mut bad = frame.clone();
        bad[offset] ^= 1;
        assert!(full.decode_response(&bad[4..]).is_err(), "byte {offset}");
    }
    let other = CommandType::GetUserPluginDir;
    for answer in [
        full.encode_success(3, 4, Granted::new(other, TypedReply::String("v".into()))?)?,
        full.encode_denial_for(Some(other), 3, 4, "denied".into())?,
    ] {
        assert!(full.decode_answer(&answer[4..], &sent.command).is_err());
    }
    let timer = PluginCommand::SetTimeout(yinz_types::units::FractionalSeconds::new(0.25));
    for (role, other, id) in [(&parent, &worker, 109), (&worker, &parent, 309)] {
        let limited = messages(|key, _| key != id)?;
        let (_, bytes) = full.prepare_callback(role, request(timer.clone()), v::MAX_FRAME)?;
        let receive = |codec: &Codec, session: &v::Session| -> Result<PluginCommand> {
            let Response::HostCall(c) = codec.decode_response(&bytes[4..])? else {
                panic!()
            };
            codec.pending(session, c.command).decode()
        };
        assert_eq!(receive(&full, role)?, timer);
        assert!(receive(&full, other).is_err());
        assert!(receive(&limited, role).is_err());
        assert!(limited
            .prepare_callback(role, request(timer.clone()), v::MAX_FRAME)
            .is_err());
        limited.prepare_callback(other, request(timer.clone()), v::MAX_FRAME)?;
    }
    Ok(())
}

#[test]
fn postcard_inventory_raw_script_never_dispatches_an_unbound_request() -> Result<()> {
    use crate::postcard::tests::{golden, messages};
    let codec = messages(|_, _| true)?;
    let session = session(false);
    let opaque = json!({"Future":{"$yinz-bytes":"%%%","$serde_json::private::RawValue":"literal","number":u64::MAX}});
    let mut call = request(PluginCommand::GetPluginIds);
    call.command = Request::Raw(opaque.clone());
    let (sent, frame) = codec.prepare_callback(&session, call, v::MAX_FRAME)?;
    golden(&frame);
    let v::RunnerMessage::HostCall(raw) = codec.decode_runner(&frame[4..])? else {
        panic!()
    };
    assert_eq!(raw.command, opaque);
    let Response::HostCall(c) = codec.decode_response(&frame[4..])? else {
        panic!()
    };
    assert!(codec.pending(&session, c.command).decode().is_err());
    let success = codec.encode_raw_success(3, 4, &opaque)?;
    golden(&success);
    assert_eq!(
        codec
            .decode_answer(&success[4..], &sent.command)?
            .reply
            .unwrap()
            .raw()?,
        opaque
    );
    let failure = codec.encode_denial_for(None, 3, 4, "invalid".into())?;
    golden(&failure);
    assert_eq!(
        codec
            .decode_answer(&failure[4..], &sent.command)?
            .reply
            .err()
            .as_deref(),
        Some("invalid")
    );
    Ok(())
}

#[test]
fn postcard_inventory_effects_require_exact_destination_events() -> Result<()> {
    use crate::postcard::tests::messages;
    use strum::IntoEnumIterator;
    use PluginCommand as C;
    let full = messages(|_, _| true)?;
    let Codec::Postcard(n) = &full else {
        unreachable!()
    };
    let rerun = crate::decode_command(json!({"RunCommandInPane":{
        "pane_id":{"Terminal":7},"command":{"path":"echo","args":[],"cwd":null,"target":null},"context":{},"keep_scrollback":true
    }}))?;
    let restart = crate::decode_command(json!({"RestartAgentPane":{
        "pane_id":{"Terminal":7},"session":"fresh","context":{}
    }}))?;
    let action = |a| C::RunAction(a, BTreeMap::new());
    let edit = Action::iter()
        .find(|a| matches!(a, Action::EditFile { .. }))
        .unwrap();
    let run = Action::iter()
        .find(|a| matches!(a, Action::Run { .. }))
        .unwrap();
    let mut tab = Action::iter()
        .find(|a| matches!(a, Action::NewTab { .. }))
        .unwrap();
    let empty_tab = tab.clone();
    let Action::NewTab { initial_panes, .. } = &mut tab else {
        unreachable!()
    };
    *initial_panes = Some(vec![CommandOrPlugin::Command(Default::default()); 2]);
    for worker in [false, true] {
        let session = session(worker);
        let offset = if worker { 200 } else { 0 };
        let mut cases = vec![
            (C::ListClients, vec![133]),
            (C::ScanHostFolder("/host".into()), vec![117]),
            (C::WatchFilesystem, vec![115, 116, 117, 118]),
            (
                C::RerunCommandPane(yinz_types::internal_ids::TerminalId::new(7)),
                vec![],
            ),
            (restart.clone(), vec![127, 131]),
            (rerun.clone(), vec![127, 131]),
            (action(run.clone()), vec![126, 127, 144]),
            (action(tab.clone()), vec![126, 127, 144]),
            (action(edit.clone()), vec![129, 130, 144]),
            (action(empty_tab.clone()), vec![144]),
        ];
        if !worker {
            cases.push((C::InterceptKeyPresses, vec![141]));
        }
        for (command, events) in cases {
            let expected: Vec<_> = events.iter().map(|id| (id + offset, 1)).collect();
            let (_, frame) =
                full.prepare_callback(&session, request(command.clone()), v::MAX_FRAME)?;
            let admit = |codec: &Codec, frame: &[u8]| -> Result<PluginCommand> {
                let Response::HostCall(c) = codec.decode_response(&frame[HEADER_LEN..])? else {
                    panic!("expected HostCall")
                };
                codec.pending(&session, c.command).decode()
            };
            let mut packet = n.decode(RunnerToHost, &frame)?;
            let Packet::Individual(m) = &mut packet else {
                unreachable!()
            };
            let MessageBody::Command(_, h, _) = &mut m.body else {
                unreachable!()
            };
            assert_eq!(h.completions, expected);
            // Even fully selected paths are invalid for the wrong destination.
            h.completions = match command {
                C::ScanHostFolder(_) => vec![(116 + offset, 1)],
                C::RerunCommandPane(_) => vec![(127 + offset, 1), (131 + offset, 1)],
                C::RestartAgentPane { .. } => vec![(126 + offset, 1), (127 + offset, 1)],
                _ => vec![(109 + offset, 1)],
            };
            let forged = n.encode(RunnerToHost, &packet)?;
            assert!(admit(&full, &forged).is_err());
            for (missing, _) in &expected {
                let limited = messages(|id, _| id != u64::from(*missing))?;
                assert!(limited
                    .prepare_callback(&session, request(command.clone()), v::MAX_FRAME)
                    .is_err());
                assert!(admit(&limited, &frame).is_err());
                assert!(admit(&limited, &forged).is_err());
            }
            // In particular a replacement needs no CommandPaneOpened.
            let minimal = messages(|id, _| {
                !(100..500).contains(&id)
                    || expected.iter().any(|&(event, _)| id == u64::from(event))
            })?;
            let (_, allowed) =
                minimal.prepare_callback(&session, request(command.clone()), v::MAX_FRAME)?;
            assert_eq!(admit(&minimal, &allowed)?, command);
        }
    }
    Ok(())
}
