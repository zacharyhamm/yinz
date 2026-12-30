use super::*;
use v1::{HostMessage, Operation};
use yinz_types::{
    compact_bytes::MAX_BYTES,
    data::{
        ContextMenuContext, ContextMenuItem, Event, PaneId, PaneInfo, PaneManifest, SessionInfo,
        TabInfo,
    },
    input::actions::Action,
    internal_ids::{PluginId, TabPosition, TerminalId},
};

fn delivery(event: Event, worker: bool) -> HostMessage {
    let event = Box::new(event);
    HostMessage::Call(v1::Call {
        exchange_id: 3,
        generation: 7,
        actor: Some(v1::Actor {
            id: 2,
            generation: None,
        }),
        entry: v1::Entry::Enter,
        group: v1::Group::Continue,
        operation: if worker {
            Operation::WorkerEvent { event }
        } else {
            Operation::ParentUpdate { event }
        },
    })
}

fn manifest(new: bool) -> PaneManifest {
    let pane = |id, title: &str, display: Option<&str>| PaneInfo {
        id,
        title: title.into(),
        display_title: display.filter(|_| new).map(str::to_owned),
        ..Default::default()
    };
    PaneManifest {
        panes: [(
            TabPosition::new(5),
            vec![
                pane(PaneId::Terminal(TerminalId::new(4)), "alpha", Some("A")),
                pane(PaneId::Plugin(PluginId::new(4)), "beta", None),
                pane(PaneId::Terminal(TerminalId::new(9)), "gamma", Some("Last")),
            ],
        )]
        .into(),
    }
}

#[test]
fn frozen_panes_preserve_following_record_and_independent_revisions() -> Result<()> {
    for (revision, mut fixture) in [
        (3, include_bytes!("panes-v1.bin").as_slice()),
        (4, include_bytes!("panes-v2.bin").as_slice()),
    ] {
        let selection = negotiate_revision(6, revision);
        assert!(selection.has(7, 1) && selection.has(20, 4));
        let codec = Codec::Postcard(selection);
        let update = delivery(Event::PaneUpdate(manifest(revision == 4)), false);
        let bytes = codec.encode_host(&update)?;
        assert!(fixture.starts_with(&bytes));
        let first = CODEC.read_payload(&mut fixture)?;
        assert_eq!(codec.decode_host(&first)?, update);
        let next = CODEC.read_payload(&mut fixture)?;
        assert!(matches!(
            codec.decode_host(&next)?,
            HostMessage::Call(v1::Call {
                operation: Operation::Tick,
                exchange_id: 4,
                ..
            })
        ));
        assert!(fixture.is_empty());
        if revision == 3 {
            let error = codec
                .encode_host(&delivery(Event::PaneUpdate(manifest(true)), false))
                .unwrap_err();
            assert!(format!("{error:#}").contains("display_title"));
            let worker = delivery(Event::PaneUpdate(manifest(true)), true);
            assert_eq!(
                codec.decode_host(&codec.encode_host(&worker)?[4..])?,
                worker
            );
            let mut wrong = first;
            wrong[5] = 4;
            assert!(Codec::Postcard(negotiate_revision(6, 4))
                .decode_host(&wrong)
                .is_err());
        }
    }
    Ok(())
}

pub(crate) fn round_trip(event: &Event, expected: &Event) -> Result<()> {
    for (id, worker) in [(6, false), (20, true)] {
        for revision in [3, 4] {
            let codec = Codec::Postcard(negotiate_revision(id, revision));
            let frame = codec.encode_host(&delivery(event.clone(), worker))?;
            assert_eq!(&frame[6..10], &[0, id as u8, 0, revision as u8]);
            let guest = codec.decode_host(&frame[4..])?;
            assert_eq!(guest, delivery(expected.clone(), worker));
        }
    }
    Ok(())
}

#[test]
fn session_manifests_stay_on_v2_and_only_guest_fields_cross() -> Result<()> {
    let mut session = SessionInfo::new("visible".into());
    session.tabs.push(TabInfo {
        name: "work".into(),
        ..Default::default()
    });
    session.panes = manifest(true);
    let pane = &mut session.panes.panes.get_mut(&TabPosition::new(5)).unwrap()[0];
    pane.metadata.insert(
        "payload".into(),
        v1::json!({"$yinz-bytes":"literal","n":u64::MAX,
            "nested":{"$serde_json::private::RawValue":"literal"}}),
    );
    pane.focus.is_focused = true;
    pane.process.exit_status = Some(-42);
    pane.process.last_hook_at_ms = Some(i64::MIN);
    let expected = session.clone();
    session.host_id = Some("private-host".into());
    session.web_peer_instance = Some("private-web".into());
    session
        .agent_finished_at_us
        .insert(PaneId::Plugin(PluginId::new(4)), 123);
    let sessions = |s| Event::SessionUpdate(vec![s], vec![]);
    round_trip(&sessions(session), &sessions(expected))?;

    let mut menu = ContextMenuContext {
        items: vec![ContextMenuItem::new("visible", vec![Action::NoOp])],
        pane_ref: Some("local/terminal_2".into()),
        ..Default::default()
    };
    let private = menu.clone();
    menu.items[0].actions.clear();
    for selected in [false, true] {
        let event = |m| {
            if selected {
                Event::ContextMenuItemSelected {
                    label: "visible".into(),
                    item_context: Default::default(),
                    context: Box::new(m),
                }
            } else {
                Event::ContextMenuRequested(Box::new(m))
            }
        };
        round_trip(&event(private.clone()), &event(menu.clone()))?;
    }
    Ok(())
}

#[test]
fn native_fields_preserve_bytes_and_legacy_codecs_still_project() -> Result<()> {
    for slot in 0..6 {
        let event = crate::event_tests::direct_event(slot, (0..=255).collect());
        round_trip(&event, &event)?;
        for codec in [
            Codec::Json,
            Codec::Postcard(negotiate_revision(6, 1)),
            Codec::Postcard(negotiate_revision(6, 2)),
        ] {
            let bytes = codec.encode_host(&delivery(event.clone(), false))?;
            let HostMessage::Call(v1::Call {
                operation: Operation::Update(e),
                ..
            }) = codec.decode_host(&bytes[4..])?
            else {
                panic!()
            };
            assert_eq!(crate::decode_event(e.event)?, event);
        }
    }
    Ok(())
}

#[test]
fn binary_budget_spans_stdout_and_stderr_on_both_sides() -> Result<()> {
    let selection = negotiate_revision(6, 4);
    let stdout = vec![255; MAX_BYTES - 1];
    let packet = |stderr: &'static [u8]| {
        Packet::UpdateV4(DeliveryV4 {
            call: call(),
            event: EventV4::Report(Box::new(Report::RunCommandResult(RunCommandResult {
                exit_code: None,
                stdout: EventBytes(&stdout),
                stderr: EventBytes(stderr),
                context: vec![],
            }))),
        })
    };
    let mut frame = selection.encode(HostToRunner, &packet(&[128]))?;
    assert_eq!(selection.decode(HostToRunner, &frame)?, packet(&[128]));
    assert!(selection.encode(HostToRunner, &packet(&[128, 0])).is_err());
    // Bypass the writer's check, extending stderr immediately before the empty context.
    let end = frame.len();
    assert_eq!(frame[end - 3..], [1, 128, 0]);
    frame[end - 3] = 2;
    frame.push(0);
    let header = CODEC.checked_size(frame.len() - 4)?.header();
    frame[..4].copy_from_slice(&header);
    let error = selection.decode(HostToRunner, &frame).unwrap_err();
    assert!(format!("{error:#}").contains("event binary limit"));
    Ok(())
}

#[test]
fn typed_reports_match_guest_views_for_both_roles() -> Result<()> {
    use yinz_types::{
        data::{ClientInfo, FileMetadata, Mouse, PaneContents, StatusSegmentView, StatusStyle},
        internal_ids::{ClientId, NotificationId},
        notifications::{
            NotificationData, NotificationDelivery, NotificationResolution, NotificationSource,
        },
        pick::PickResult,
        tab_bar::TabTitle,
        units::UnixMillis,
    };
    let terminal = TerminalId::new(42);
    let pane = PaneId::Terminal(terminal);
    let plugin = PaneId::Plugin(PluginId::new(42));
    let client = ClientId::new(900);
    let notice = NotificationData {
        id: NotificationId::new(97),
        received_at_unix_ms: UnixMillis::new(80),
        source: NotificationSource::Osc99,
        pane_id: Some(pane),
        plugin_id: None,
        title: "notice".into(),
        body: "body".into(),
        delivery: NotificationDelivery::Both,
    };
    let context = BTreeMap::from([("job".into(), "12".into())]);
    for event in [
        Event::TabUpdate(vec![TabInfo {
            name: "alpha +1".into(),
            title: Some(TabTitle {
                before: "🔔 ".into(),
                names: vec!["alpha".into(), "beta + gamma".into()],
                after: " (done)".into(),
                after_short: " 2 (done)".into(),
            }),
            active: true,
            focus_history_rank: Some(3),
            other_focused_clients: vec![client],
            other_focused_client_slots: vec![yinz_types::multiplayer::ColorSlot::new(3)],
            ..Default::default()
        }]),
        Event::ListClients(vec![ClientInfo::new(client, plugin, "test".into(), true)]),
        Event::ClientTimezoneChanged {
            client_id: client,
            timezone: Some("Europe/Paris".into()),
        },
        Event::PaneRenderReport(
            [
                (
                    pane,
                    PaneContents {
                        viewport: vec!["hello".into()],
                        ..Default::default()
                    },
                ),
                (
                    plugin,
                    PaneContents {
                        is_scrolled: true,
                        ..Default::default()
                    },
                ),
            ]
            .into(),
        ),
        Event::Key("Ctrl a".parse().unwrap()),
        Event::Mouse(Mouse::Hold(-123, 511)),
        Event::FileSystemRead(vec![(
            "/file".into(),
            Some(FileMetadata {
                is_file: true,
                len: u64::MAX,
                ..Default::default()
            }),
        )]),
        Event::CommandPaneExited(terminal, Some(i32::MIN), context.clone()),
        Event::EditPaneOpened(terminal, context.clone()),
        Event::CommandChanged(pane, vec!["cmd".into()], true, vec![client]),
        Event::PaneClosed(plugin),
        Event::NotificationResolved(NotificationResolution {
            original: notice,
            title: "resolved".into(),
            body: "final".into(),
            delivery: NotificationDelivery::Desktop,
            suppressed: false,
            fallback_reason: None,
        }),
        Event::PickResult(PickResult {
            request_id: "ticket".into(),
            result: Ok(Some("picked".into())),
        }),
        Event::Hook {
            point: yinz_types::input::hooks::HookPoint::AgentExit,
            payload: yinz_types::data::HookPayload::AgentExit(context),
        },
        Event::AgentEvent(yinz_types::agent::AgentEvent {
            raw: r#"{"$yinz-bytes":"AA=="}"#.into(),
            ..Default::default()
        }),
        Event::AgentProvidersChanged(vec![Default::default()]),
        Event::ProjectProvidersChanged(vec![yinz_types::project_provider::ProjectProvider {
            id: "example".into(),
            priority: -7,
            plugin_id: 8,
            generation: u64::MAX,
        }]),
        Event::StatusSegments(vec![StatusSegmentView {
            text: "alert".into(),
            style: StatusStyle::Warning,
            handle: Some("per-client".into()),
        }]),
        Event::StatusSegmentActivated("id".into()),
        Event::ContextMenuEntryActivated("item".into()),
    ] {
        let expected = crate::decode_event(crate::encode_event(&event)?)?;
        round_trip(&event, &expected)?;
    }
    Ok(())
}

#[test]
fn typed_delivery_reserves_json_for_unmigrated_events() -> Result<()> {
    let selection = negotiate_revision(20, 3);
    let packet = Packet::EventV3(DeliveryV3 {
        call: call(),
        event: EventV3::Legacy(Json(r#"{"PaneUpdate":{"panes":{}}}"#)),
    });
    let forged = selection.encode(HostToRunner, &packet)?;
    let codec = Codec::Postcard(selection);
    assert!(codec.decode_host(&forged[4..]).is_err());
    for event in [
        Event::InitialKeybinds(vec![]),
        Event::ModeUpdate(Default::default()),
        crate::event_tests::changed(vec![255], vec![128]),
    ] {
        let frame = codec.encode_host(&delivery(event.clone(), true))?;
        let HostMessage::Call(v1::Call {
            operation: Operation::Event(e),
            ..
        }) = codec.decode_host(&frame[4..])?
        else {
            panic!()
        };
        assert_eq!(crate::decode_event(e.event)?, event);
    }
    Ok(())
}
