use super::*;
use crate::schema_tests::replies::sample;
use std::collections::HashSet;
use strum::IntoEnumIterator;
use yinz_types::{
    data::{PaneContents, PaneTree, SessionInfo, SessionListSnapshot},
    internal_ids::{AttachmentGeneration, ClientId},
};

fn received(codec: &Codec, session: &v::Session, frame: &[u8]) -> Result<PluginCommand> {
    let Response::HostCall(call) = codec.decode_response(&frame[HEADER_LEN..])? else {
        bail!("expected a callback")
    };
    codec.pending(session, call.command).decode()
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

        let mut raw = request(command.clone());
        raw.command = Request::Raw(value);
        let (_, raw_frame) = binary.prepare_callback(&session, raw, v::MAX_FRAME)?;
        assert_eq!(received(&binary, &session, &raw_frame)?, decoded);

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
    let reply = codec.decode_answer(&frame[HEADER_LEN..], &ExpectedReply::Control(kind))?;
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
    for revision in [1, 2, 3] {
        let older = peer(|id, rev| id < 21 && rev <= revision);
        let (old, legacy) =
            older.prepare_callback(&session, request(command.clone()), v::MAX_FRAME)?;
        assert_eq!(received(&older, &session, &legacy)?, command);
        assert!(received(&codec, &session, &legacy).is_err());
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
        assert!(codec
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
fn invalid_targets_and_lossy_confirmations_never_reach_dispatch() -> Result<()> {
    let session = session(false);
    let codec = peer(|_, _| true);
    let Codec::Postcard(n) = &codec else { panic!() };
    for value in [
        json!({"DeleteConfirmedSession":["session",""]}),
        json!({"KillConfirmedSessions":[["session",""]]}),
        json!({"RunCommandInPane":{"pane_id":{"Plugin":7},"command":{"path":"x"},"context":{}}}),
        json!({"OpenCommandPane":[{"target":{"Ssh":{"host":" "}}},{}]}),
        json!({"OpenCommandPane":[{"target":{"Bubblewrap":{"root":"relative"}}},{}]}),
        json!({"ArrangePanes":{"Stack":[{"Terminal":7},{"Terminal":7}]}}),
        json!({"SwitchSession":{"tab_incarnation":"other"}}),
        json!({"AdoptOrphanedPane":{"host_id":"","placement":"Floating"}}),
        json!({"SwitchSessionDestination":{"Prepare":{"id":"id","target":{"destination":"Local","name":"work","saved":true}}}}),
    ] {
        let cmd = crate::decode_command(value.clone())?;
        assert!(
            codec
                .prepare_callback(&session, request(cmd.clone()), v::MAX_FRAME)
                .is_err(),
            "{value}"
        );
        let model = ControlModel::expected(CommandType::from(&cmd))?;
        let forged = Packet::ControlCall(ControlCall {
            exchange_id: 3,
            actor: None,
            permission_id: None,
            model,
            command: Box::new(Control::project(&cmd)?),
        });
        assert!(
            received(&codec, &session, &n.encode(RunnerToHost, &forged)?).is_err(),
            "{value}"
        );
    }
    let attached = ClientId::for_attachment(7, AttachmentGeneration([9; 16]));
    let cmd = PluginCommand::DisconnectConfirmedClients(vec![attached]);
    for peer in [codec, Codec::Json, peer(|id, _| id < 21)] {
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
fn raw_session_requests_cannot_discard_new_ownership_fields() {
    let codec = peer(|_, _| true);
    for value in [
        json!({"SwitchSession":{"name":"work","host_id":"other"}}),
        json!({"WarpPaneToSession":{"pane_id":{"Terminal":3},"to_session":"work","placement":"Floating","run":"confirmed"}}),
        json!({"SwitchSessionDestination":{"Prepare":{"id":"id","target":{"destination":"Local","name":"work","saved":false,"generation":"old"}}}}),
    ] {
        let mut call = request(PluginCommand::Detach);
        call.command = Request::Raw(value);
        assert!(codec
            .prepare_callback(&session(false), call, v::MAX_FRAME)
            .is_err());
    }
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
                codec.decode_answer(&frame[HEADER_LEN..], &ExpectedReply::Control(expected));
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
    let reply = binary.decode_answer(&frame[HEADER_LEN..], &ExpectedReply::Control(kind))?;
    assert_eq!(reply.reply.unwrap().raw()?, listing);
    Ok(())
}
