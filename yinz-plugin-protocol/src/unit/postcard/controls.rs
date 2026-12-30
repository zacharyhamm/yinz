use super::*;
use crate::schema_tests::replies::sample;
use std::collections::HashSet;
use strum::IntoEnumIterator;
use yinz_types::{
    data::{PaneContents, PaneTree, SessionInfo, SessionListSnapshot},
    internal_ids::{AttachmentGeneration, ClientId, TabPosition},
};

fn received(codec: &Codec, session: &v::Session, frame: &[u8]) -> Result<PluginCommand> {
    let Response::HostCall(call) = codec.decode_response(&frame[HEADER_LEN..])? else {
        bail!("expected a callback")
    };
    codec.pending(session, call.command).decode()
}

fn control_codecs() -> [Codec; 6] {
    [
        Codec::Json,
        peer(|id, rev| id < 21 && rev == 1),
        peer(|id, rev| id < 21 && rev <= 2),
        peer(|id, rev| id < 21 && rev <= 3),
        peer(|id, _| id < 21),
        peer(|_, _| true),
    ]
}

fn raw_call(value: Value) -> v::HostCall<Request> {
    v::HostCall {
        command: Request::Raw(value),
        ..request(PluginCommand::Detach)
    }
}

// Bypass SDK preparation to exercise the host's own admission check.
fn unchecked_json(codec: &Codec, value: &Value) -> Result<Vec<u8>> {
    match codec {
        Codec::Json => CODEC
            .encode_json(&Outgoing::HostCall(raw_call(value.clone())))
            .context("encode test callback"),
        Codec::Postcard(n) => n.callback(3, None, None, &Model::Legacy(()), &value.to_string()),
    }
}

#[test]
fn all_control_pairs_match_v1_without_dispatching_effects() -> Result<()> {
    let session = session(false);
    let binary = peer(|_, _| true);
    let mut seen = HashSet::new();
    for line in include_str!("controls.jsonl").lines() {
        let value = v::literal::parse(line).with_context(|| line)?;
        let command = crate::decode_command(value.clone()).with_context(|| line)?;
        let kind = CommandType::from(&command);
        assert!(seen.insert(kind));
        let mut call = request(command.clone());
        call.actor = Some(Some(v::Actor {
            id: 7,
            generation: Some("generation".into()),
        }));
        call.permission_id = Some("permission".into());
        let (sent, frame) = binary
            .prepare_callback(&session, call, v::MAX_FRAME)
            .with_context(|| line)?;
        assert!(matches!(sent.command, ExpectedReply::Control(k) if k == kind));
        assert_eq!(&frame[6..10], &[0, 21, 0, 1]);
        let Response::HostCall(call) = binary.decode_response(&frame[HEADER_LEN..])? else {
            panic!()
        };
        assert_eq!(call.actor, sent.actor);
        assert_eq!(call.permission_id, sent.permission_id);
        assert_eq!(call.exchange_id, sent.exchange_id);
        let decoded = binary.pending(&session, call.command).decode()?;
        assert_eq!(decoded, command, "{kind}");

        for codec in [&binary, &Codec::Json] {
            let (_, raw_frame) =
                codec.prepare_callback(&session, raw_call(value.clone()), v::MAX_FRAME)?;
            assert_eq!(received(codec, &session, &raw_frame)?, decoded);
        }

        let (json_sent, json_frame) =
            Codec::Json.prepare_callback(&session, request(command), v::MAX_FRAME)?;
        assert_eq!(received(&Codec::Json, &session, &json_frame)?, decoded);
        let answer = |codec: &Codec| codec.encode_success(3, 4, Granted::new(kind, sample(kind))?);
        let frame = answer(&binary)?;
        assert_eq!(&frame[6..10], &[0, 22, 0, 1]);
        let receive = |codec: &Codec, bytes: &[u8], expected: &ExpectedReply| -> Result<_> {
            let reply = codec.decode_answer(&bytes[HEADER_LEN..], expected)?;
            assert_eq!((reply.exchange_id, reply.next_id), (3, 4));
            Ok(reply.reply.unwrap())
        };
        let json = answer(&Codec::Json)?;
        assert_eq!(
            receive(&binary, &frame, &sent.command)?.typed(kind)?,
            receive(&Codec::Json, &json, &json_sent.command)?.typed(kind)?,
            "{kind}"
        );
        assert_eq!(
            receive(&binary, &frame, &sent.command)?.raw()?,
            receive(&Codec::Json, &json, &json_sent.command)?.raw()?,
            "{kind}"
        );
    }
    assert_eq!(seen.len(), 189);
    for kind in CommandType::iter() {
        assert_eq!(seen.contains(&kind), Control::covers(kind), "{kind}");
    }
    Ok(())
}

#[test]
fn no_json_or_marker_budget_for_large_writes_and_scrollback() -> Result<()> {
    let codec = peer(|_, _| true);
    let session = session(false);
    let bytes = [0, 255, 128, 1].repeat(MAX_JSON / 4 + 1);
    let cmd = PluginCommand::Write(bytes.clone());
    crate::encode::REJECT_PROJECTION.set(true);
    let (_, frame) = codec.prepare_callback(&session, request(cmd.clone()), v::MAX_FRAME)?;
    crate::encode::REJECT_PROJECTION.set(false);
    assert!(frame.ends_with(&bytes));
    assert_eq!(received(&codec, &session, &frame)?, cmd);
    assert!(codec
        .prepare_callback(&session, request(cmd), frame.len() - HEADER_LEN - 1)
        .is_err());
    let kind = CommandType::GetPaneScrollback;
    let reply = || {
        TypedReply::Scrollback(Some(PaneContents {
            lines_above_viewport: vec!["λ".repeat(MAX_JSON / 2 + 1)],
            viewport: vec!["screen".into()],
            ..Default::default()
        }))
    };
    let receive = |codec: &Codec, expected| -> Result<_> {
        let frame = codec.encode_success(3, 4, Granted::new(kind, reply())?)?;
        codec
            .decode_answer(&frame[HEADER_LEN..], &expected)?
            .reply
            .unwrap()
            .typed(kind)
    };
    assert_eq!(
        receive(&codec, ExpectedReply::Control(kind))?,
        receive(&Codec::Json, ExpectedReply::Previous(Model::Legacy(())))?
    );
    Ok(())
}

#[test]
fn literal_metadata_survives_write_report_and_removal() -> Result<()> {
    let session = session(false);
    let setter = v::literal::parse(
        include_str!("controls.jsonl")
            .lines()
            .find(|line| line.starts_with(r#"{"SetPaneMetadata""#))
            .unwrap(),
    )?;
    for codec in control_codecs() {
        let mut pane = crate::reply_tests::pane().1;
        let mut tabs = crate::reply_tests::pane_tabs().1;
        let set = crate::decode_command(setter.clone())?;
        let PluginCommand::SetPaneMetadata(id, key, value) = &set else {
            panic!()
        };
        pane.id = *id;
        assert_eq!(value, &setter["SetPaneMetadata"][2]);
        for call in [raw_call(setter.clone()), request(set.clone())] {
            let (_, frame) = codec.prepare_callback(&session, call, v::MAX_FRAME)?;
            assert_eq!(received(&codec, &session, &frame)?, set);
        }
        for present in [true, false] {
            if present {
                pane.metadata.insert(key.clone(), value.clone());
                tabs.tabs[0]
                    .descriptor
                    .metadata
                    .insert(key.clone(), value.clone());
            } else {
                let remove = PluginCommand::RemovePaneMetadata(*id, key.clone());
                let (_, frame) =
                    codec.prepare_callback(&session, request(remove.clone()), v::MAX_FRAME)?;
                assert_eq!(received(&codec, &session, &frame)?, remove);
                pane.metadata.remove(key);
                tabs.tabs[0].descriptor.metadata.remove(key);
            }
            pane.pane_tabs = Some(tabs.clone());
            let mut sessions = crate::reply_tests::sessions().1;
            sessions.live_sessions[1]
                .panes
                .panes
                .get_mut(&TabPosition::new(3))
                .unwrap()
                .push(pane.clone());
            for (kind, report) in [
                (
                    CommandType::GetPaneInfo,
                    TypedReply::PaneInfo(Some(pane.clone())),
                ),
                (
                    CommandType::PaneTabs,
                    TypedReply::PaneTabs(Some(tabs.clone())),
                ),
                (
                    CommandType::GetSessionList,
                    TypedReply::SessionList(sessions),
                ),
            ] {
                let expected = if matches!(&codec, Codec::Postcard(n) if n.controls()?) {
                    ExpectedReply::Control(kind)
                } else {
                    ExpectedReply::Previous(Model::Legacy(()))
                };
                let wire = control_json(&report)?;
                let frame = codec.encode_success(3, 4, Granted::new(kind, report)?)?;
                let read = || -> Result<_> {
                    Ok(codec
                        .decode_answer(&frame[HEADER_LEN..], &expected)?
                        .reply
                        .unwrap())
                };
                assert_eq!(read()?.raw()?, wire);
                let typed = read()?
                    .typed(kind)
                    .with_context(|| format!("read {kind} on {}", codec.name()))?;
                assert_eq!(control_json(&typed)?, wire);
                let mut invalid = wire;
                invalid["unexpected"] = json!(true);
                assert!(crate::decode_typed_reply(&kind, invalid).is_err());
            }
        }
    }
    Ok(())
}

#[test]
fn session_snapshot_omits_checkpoint_state() -> Result<()> {
    let mut live = SessionInfo::new("work".into());
    let visible = live.clone();
    live.host_id = Some("private-host".into());
    live.web_peer_instance = Some("private-web".into());
    live.agent_finished_at_us.insert(Default::default(), 123);
    let snapshot = |s| {
        TypedReply::SessionList(SessionListSnapshot {
            live_sessions: vec![s],
            resurrectable_sessions: vec![],
        })
    };
    let codec = peer(|_, _| true);
    let kind = CommandType::GetSessionList;
    let frame = codec.encode_success(3, 4, Granted::new(kind, snapshot(live))?)?;
    assert!(!frame.windows(7).any(|s| s == b"private"));
    let reply = codec.decode_answer(&frame[HEADER_LEN..], ExpectedReply::Control(kind))?;
    assert_eq!(reply.reply.unwrap().typed(kind)?, snapshot(visible));
    Ok(())
}

#[test]
fn both_peers_require_the_pair_and_original_model() -> Result<()> {
    let session = session(false);
    let codec = peer(|_, _| true);
    let Codec::Postcard(n) = &codec else { panic!() };
    let command = PluginCommand::DeleteConfirmedSession("work".into(), "save-2".into());
    let (sent, valid) = codec.prepare_callback(&session, request(command.clone()), v::MAX_FRAME)?;
    for missing in [21, 22] {
        let partial = peer(|id, _| id != missing);
        assert!(partial
            .prepare_callback(&session, request(command.clone()), v::MAX_FRAME)
            .is_err());
        assert!(received(&partial, &session, &valid).is_err());
    }
    for revision in [1, 2, 3, 4] {
        let older = peer(|id, rev| id < 21 && rev <= revision);
        // Match the outer callback revision so the rejection tests the control pair.
        let paired = peer(|_, rev| rev <= revision);
        let (old, legacy) =
            older.prepare_callback(&session, request(command.clone()), v::MAX_FRAME)?;
        assert_eq!(received(&older, &session, &legacy)?, command);
        assert!(received(&paired, &session, &legacy).is_err());
        let frame = older.encode_success(
            3,
            4,
            Granted::new(
                CommandType::DeleteConfirmedSession,
                TypedReply::Boolean(true),
            )?,
        )?;
        assert_eq!(
            older
                .decode_answer(&frame[HEADER_LEN..], &old.command)?
                .reply
                .unwrap()
                .raw()?,
            true
        );
        assert!(paired
            .decode_answer(&frame[HEADER_LEN..], &sent.command)
            .is_err());
    }
    let Packet::ControlCall(mut call) = n.decode(RunnerToHost, &valid)? else {
        panic!()
    };
    call.model = ControlModel::Unit(());
    let wrong = n.encode(RunnerToHost, &Packet::ControlCall(call))?;
    assert!(received(&codec, &session, &wrong).is_err());
    let frame = codec.encode_success(
        3,
        4,
        Granted::new(CommandType::Detach, TypedReply::Unit(()))?,
    )?;
    assert!(codec
        .decode_answer(&frame[HEADER_LEN..], &sent.command)
        .is_err());
    let denied = codec.encode_denial(3, 4, "permission denied".into())?;
    assert_eq!(
        codec
            .decode_answer(&denied[HEADER_LEN..], &sent.command)?
            .reply
            .err()
            .as_deref(),
        Some("permission denied")
    );
    Ok(())
}

#[test]
fn typed_unit_successes_are_not_interchangeable() -> Result<()> {
    let codec = peer(|_, _| true);
    let session = session(false);
    let exchange = |command: PluginCommand| -> Result<_> {
        let kind = CommandType::from(&command);
        let (sent, _) = codec.prepare_callback(&session, request(command), v::MAX_FRAME)?;
        let frame = codec.encode_success(3, 4, Granted::new(kind, TypedReply::Unit(()))?)?;
        Ok((sent.command, frame))
    };
    let exchanges = [
        exchange(PluginCommand::Reconfigure("mode".into(), false))?,
        exchange(PluginCommand::Write(vec![0, 255]))?,
        exchange(PluginCommand::ExecCmd(vec!["echo".into()]))?,
    ];
    for (i, (expected, _)) in exchanges.iter().enumerate() {
        for (j, (_, frame)) in exchanges.iter().enumerate() {
            assert_eq!(
                codec.decode_answer(&frame[HEADER_LEN..], expected).is_ok(),
                i == j
            );
        }
    }
    Ok(())
}

#[test]
fn orphan_adoption_requires_a_supervisor_on_both_peers() -> Result<()> {
    assert_invalid_target(json!({"AdoptOrphanedPane":{"host_id":"","placement":"Floating"}}))
}

#[test]
fn invalid_targets_and_lossy_confirmations_never_reach_dispatch() -> Result<()> {
    for value in [
        json!({"DeleteConfirmedSession":["session",""]}),
        json!({"KillConfirmedSessions":[["session",""]]}),
        json!({"RunCommandInPane":{"pane_id":{"Plugin":7},"command":{"path":"x"},"context":{}}}),
        json!({"GetPanePid":{"pane_id":{"Plugin":7}}}),
        json!({"GetPaneCwd":{"pane_id":{"Plugin":7}}}),
        json!({"ReplaceMultipaneChild":{"id":230,"slot":2,"child":{"Existing":{"Terminal":7}}}}),
        json!({"OpenCommandPane":[{"target":{"Ssh":{"host":" "}}},{}]}),
        json!({"OpenCommandPane":[{"target":{"Bubblewrap":{"root":"relative"}}},{}]}),
        json!({"ArrangePanes":{"Stack":[{"Terminal":7},{"Terminal":7}]}}),
        json!({"SwitchSession":{"tab_incarnation":"other"}}),
        json!({"GetSessionInventory":""}),
        json!({"SwitchSessionDestination":{"Prepare":{"id":"id","target":{"destination":"Local","name":"work","saved":true}}}}),
    ] {
        assert_invalid_target(value)?;
    }
    let session = session(false);
    let attached = ClientId::for_attachment(7, AttachmentGeneration([9; 16]));
    let cmd = PluginCommand::DisconnectConfirmedClients(vec![attached]);
    for peer in control_codecs() {
        assert!(peer
            .prepare_callback(&session, request(cmd.clone()), v::MAX_FRAME)
            .is_err());
    }
    Ok(())
}

#[test]
fn recursive_arrangements_are_bounded_before_projection() {
    let codec = peer(|_, _| true);
    let mut tree = PaneTree::Pane(Default::default());
    for _ in 0..=MAX_DEPTH {
        tree = PaneTree::Row(vec![(1, tree)]);
    }
    let call = request(PluginCommand::ArrangePanes(tree));
    assert!(codec
        .prepare_callback(&session(false), call, v::MAX_FRAME)
        .is_err());
}

#[test]
fn raw_session_requests_cannot_discard_new_ownership_fields() -> Result<()> {
    let session = session(false);
    for value in [
        json!({"SwitchSession":{"name":"work","host_id":"other"}}),
        json!({"WarpPaneToSession":{"pane_id":{"Terminal":3},"to_session":"work","placement":"Floating","run":"confirmed"}}),
        json!({"SwitchSessionDestination":{"Prepare":{"id":"id","target":{"destination":"Local","name":"work","saved":false,"generation":"old"}}}}),
    ] {
        for codec in control_codecs() {
            let call = v::RunnerMessage::HostCall(v::HostCall {
                exchange_id: 3,
                actor: None,
                permission_id: None,
                command: value.clone(),
            });
            assert!(
                codec
                    .prepare_callback(&session, raw_call(value.clone()), v::MAX_FRAME)
                    .is_err(),
                "{value}"
            );
            assert!(codec.encode_runner(&call, v::MAX_FRAME).is_err(), "{value}");
            let frame = unchecked_json(&codec, &value)?;
            assert!(
                codec.decode_runner(&frame[HEADER_LEN..]).is_err(),
                "{value}"
            );
            assert!(received(&codec, &session, &frame).is_err(), "{value}");
        }
    }
    Ok(())
}

fn assert_invalid_target(value: Value) -> Result<()> {
    let session = session(false);
    let command = crate::decode_command(value.clone())?;
    let runner = v::RunnerMessage::HostCall(v::HostCall {
        exchange_id: 3,
        actor: None,
        permission_id: None,
        command: value.clone(),
    });
    for codec in control_codecs() {
        for call in [raw_call(value.clone()), request(command.clone())] {
            assert!(
                codec
                    .prepare_callback(&session, call, v::MAX_FRAME)
                    .is_err(),
                "{value}"
            );
        }
        assert!(
            codec.encode_runner(&runner, v::MAX_FRAME).is_err(),
            "{value}"
        );
        let frame = if let Codec::Postcard(n) = &codec
            && n.controls()?
        {
            n.encode(
                RunnerToHost,
                &Packet::ControlCall(ControlCall {
                    exchange_id: 3,
                    actor: None,
                    permission_id: None,
                    model: ControlModel::expected(CommandType::from(&command))?,
                    command: Box::new(Control::project(&command)?),
                }),
            )?
        } else {
            unchecked_json(&codec, &value)?
        };
        assert!(
            codec.decode_runner(&frame[HEADER_LEN..]).is_err(),
            "{value}"
        );
        assert!(received(&codec, &session, &frame).is_err(), "{value}");
    }
    Ok(())
}

#[test]
fn malformed_session_names_and_overflowing_tab_positions_fail_on_both_peers() -> Result<()> {
    for value in [
        json!({"WarpTabToSession":{"tab_id":10,"to_session":"./work"}}),
        json!({"WarpTabFromSession":{"tab_id":10,"from_session":"bad/name"}}),
        json!({"WarpPaneFromSession":{"pane_id":{"Plugin":3},"from_session":"  ","placement":"Floating"}}),
        json!({"WarpPaneToSession":{"pane_id":{"Terminal":3},"to_session":"..","placement":"Floating"}}),
        json!({"KillConfirmedSessions":[["work","run"],[" ","run"]]}),
        json!({"DeleteConfirmedSession":["bad/name","saved"]}),
        json!({"SwitchSession":{"name":""}}),
        json!({"SwitchSession":{"name":"bad\0name","tab_incarnation":"live"}}),
        json!({"SwitchSessionDestination":{"Prepare":{"id":"id","target":{"destination":"Local","name":".","saved":false}}}}),
        json!({"SwitchSessionDestination":{"NewRemote":{"id":"id","host":"builder","name":"bad/name"}}}),
        json!({"KillSessions":[".session-locks"]}),
        json!({"RenameSession":".session-creation-locks"}),
        json!({"GetSessionRun":"pty-broker-v1.sock"}),
        json!({"RenameTab":[u32::MAX,"name"]}),
        json!({"GoToTab":u32::MAX}),
    ] {
        assert_invalid_target(value)?;
    }
    Ok(())
}

#[test]
fn session_defaults_confirmations_and_tab_boundaries_survive_negotiation() -> Result<()> {
    let session = session(false);
    for value in [
        json!({"AdoptOrphanedPane":{"host_id":"supervisor-1","placement":"Floating"}}),
        json!({"RunCommandInPane":{"pane_id":{"Terminal":7},"command":{"path":"x"},"context":{}}}),
        json!({"SwitchSession":{}}),
        json!({"SwitchSession":{"name":null,"tab_incarnation":null}}),
        json!({"SwitchSession":{"name":"my work","tab_position":0,"pane_id":[7,true],"tab_incarnation":"live"}}),
        json!({"SwitchSessionDestination":{"NewRemote":{"id":"id","host":"builder"}}}),
        json!({"WarpTabToSession":{"tab_id":10,"to_session":"pty-broker-v1"}}),
        json!({"RenameTab":[0,"first"]}),
        json!({"RenameTab":[u32::MAX - 1,"last"]}),
        json!({"RenameTabWithId":[u32::MAX,"stable"]}),
    ] {
        let command = crate::decode_command(value.clone())?;
        for codec in control_codecs() {
            for call in [raw_call(value.clone()), request(command.clone())] {
                let (_, frame) = codec.prepare_callback(&session, call, v::MAX_FRAME)?;
                let message = codec.decode_runner(&frame[HEADER_LEN..])?;
                assert_eq!(codec.encode_runner(&message, v::MAX_FRAME)?, frame);
                assert_eq!(received(&codec, &session, &frame)?, command, "{value}");
            }
        }
    }
    Ok(())
}

#[test]
fn unknown_raw_calls_remain_opaque_for_scripted_peers() -> Result<()> {
    let session = session(false);
    let value = json!({"FutureCommand":{"pane_id":{"Plugin":7}}});
    for codec in control_codecs() {
        let (_, frame) = codec.prepare_callback(&session, raw_call(value.clone()), v::MAX_FRAME)?;
        let v::RunnerMessage::HostCall(call) = codec.decode_runner(&frame[HEADER_LEN..])? else {
            panic!()
        };
        assert_eq!(call.command, value);
        assert!(received(&codec, &session, &frame).is_err());
    }
    Ok(())
}

#[test]
fn launch_nullability_and_pane_kinds_are_distinct_on_the_wire() -> Result<()> {
    use crate::LaunchReply::*;
    use CommandType::*;
    let codec = peer(|_, _| true);
    for (kind, value) in [
        (OpenTerminal, NullableTerminal(None)),
        (OpenPluginPaneFloating, NullablePlugin(None)),
        (
            OpenCommandPaneInGitCheckoutNearPlugin,
            Terminal(yinz_types::internal_ids::TerminalId::new(7)),
        ),
        (
            OpenPluginPaneInPlaceOfPaneId,
            Plugin(yinz_types::internal_ids::PluginId::new(7)),
        ),
    ] {
        let frame =
            codec.encode_success(3, 4, Granted::new(kind, TypedReply::Launch(value.clone()))?)?;
        for expected in [
            OpenTerminal,
            OpenPluginPaneFloating,
            OpenCommandPaneInGitCheckoutNearPlugin,
            OpenPluginPaneInPlaceOfPaneId,
        ] {
            let answer =
                codec.decode_answer(&frame[HEADER_LEN..], ExpectedReply::Control(expected));
            if expected == kind {
                assert_eq!(
                    answer?.reply.unwrap().typed(kind)?,
                    TypedReply::Launch(value.clone())
                );
            } else {
                assert!(answer.is_err());
            }
        }
    }
    Ok(())
}

#[test]
fn destination_switch_preserves_expected_occupant_and_remote_listing() -> Result<()> {
    let binary = peer(|_, _| true);
    let session = session(false);
    let source = json!({"destination":{"Remote":"builder"},"name":"work","slot":4});
    let occupant = json!({"destination":"Local","name":"work","slot":5});
    for operation in [
        json!({"MoveBookmark":{"bookmark":source,"slot":5,"expected":occupant}}),
        json!({"AssignBookmark":{"bookmark":source,"expected":null}}),
        json!({"ListRemote":{"id":"poll-1","host":"builder"}}),
        json!({"NewRemote":{"id":"start-1","host":"builder","name":null}}),
        json!({"Commit":"switch-1"}),
        json!({"Cancel":"switch-2"}),
    ] {
        let value = json!({"SwitchSessionDestination":operation});
        let command = crate::decode_command(value.clone())?;
        let (_, frame) = binary.prepare_callback(&session, request(command), v::MAX_FRAME)?;
        let decoded = received(&binary, &session, &frame)?;
        assert_eq!(crate::encode_command(decoded)?, value);
    }
    let listing = json!({"RemoteSessions":{"id":"poll-1","host":"builder","entries":[{
        "destination":{"Remote":"builder"},"name":"work","current":false,"saved":false,"status":"live"
    }]}});
    let kind = CommandType::SwitchSessionDestination;
    let result = crate::decode_typed_reply(&kind, listing.clone())?;
    let frame = binary.encode_success(3, 4, Granted::new(kind, result)?)?;
    let reply = binary.decode_answer(&frame[HEADER_LEN..], ExpectedReply::Control(kind))?;
    assert_eq!(reply.reply.unwrap().raw()?, listing);
    Ok(())
}
