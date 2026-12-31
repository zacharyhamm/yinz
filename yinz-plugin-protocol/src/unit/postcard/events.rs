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
fn postcard_inventory_frozen_panes_preserve_following_record_and_independent_revisions(
) -> Result<()> {
    for (revision, mut fixture) in [
        (3, include_bytes!("panes-v1.bin").as_slice()),
        (4, include_bytes!("panes-v2.bin").as_slice()),
    ] {
        let selection = negotiate_revision(6, revision);
        assert!(selection.has(7, 1) && selection.has(20, 7));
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
            let mut last = manifest(false);
            last.panes.get_mut(&TabPosition::new(5)).unwrap()[2].display_title =
                Some(String::new());
            let error = codec
                .encode_host(&delivery(Event::PaneUpdate(last), false))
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
        for revision in [3, 4, 5, 6, 7] {
            let codec = Codec::Postcard(negotiate_revision(id, revision));
            let frame = codec.encode_host(&delivery(event.clone(), worker))?;
            assert_eq!(&frame[6..10], &[0, id as u8, 0, revision as u8]);
            let guest = codec.decode_host(&frame[4..])?;
            let native_since = match event {
                Event::PluginDataChanged { .. } => 6,
                Event::UserAction(..)
                | Event::ActionComplete(..)
                | Event::ModeUpdate(_)
                | Event::InitialKeybinds(_) => 5,
                _ => 3,
            };
            if revision >= native_since {
                assert_eq!(guest, delivery(expected.clone(), worker));
            } else {
                let HostMessage::Call(call) = guest else {
                    panic!("missing delivery")
                };
                let data = match (worker, call.operation) {
                    (false, Operation::Update(e)) | (true, Operation::Event(e)) => e.event,
                    _ => panic!("expected legacy event"),
                };
                assert_eq!(&crate::decode_event(data)?, expected);
            }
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
fn postcard_inventory_events_for_both_roles() -> Result<()> {
    use strum::IntoEnumIterator;
    use yinz_types::data::{CopyDestination, EventType, HostTerminalThemeMode, PermissionStatus};
    let mut seen = std::collections::HashSet::new();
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
    let individual = messages(|_, _| true)?;
    let older = messages(|_, rev| rev == 1)?;
    for event in [
        Event::NotificationReceived(notice.clone()),
        Event::NotificationRequested(notice.clone()),
        Event::ModeUpdate(Default::default()),
        Event::PaneUpdate(manifest(false)),
        Event::PaneTabsUpdate(vec![]),
        Event::Timer(yinz_types::units::FractionalSeconds::new(0.25)),
        Event::CopyToClipboard(CopyDestination::System),
        Event::SystemClipboardFailure,
        Event::InputReceived,
        Event::Visible(true),
        Event::CustomMessage("answer".into(), "42".into()),
        Event::FileSystemCreate(vec![]),
        Event::FileSystemUpdate(vec![]),
        Event::FileSystemDelete(vec![]),
        Event::PermissionRequestResult(PermissionStatus::Denied),
        Event::SessionUpdate(
            vec![],
            vec![("saved".into(), std::time::Duration::new(129, 987_654_321))],
        ),
        crate::event_tests::direct_event(0, vec![255]),
        crate::event_tests::direct_event(2, vec![255]),
        crate::event_tests::direct_event(3, vec![255]),
        crate::event_tests::direct_event(4, vec![255]),
        crate::event_tests::direct_event(5, vec![255]),
        Event::CommandPaneOpened(terminal, context.clone()),
        Event::EditPaneExited(terminal, Some(1), context.clone()),
        Event::CommandPaneReRun(terminal, context.clone()),
        Event::FailedToWriteConfigToDisk {
            file_path: None,
            reason: Some("full".into()),
        },
        Event::HostFolderChanged("/work".into()),
        Event::FailedToChangeHostFolder(None),
        Event::PastedText("hello".into()),
        Event::ConfigWasWrittenToDisk,
        Event::BeforeClose,
        Event::CellPixelSizeChanged(None),
        Event::InterceptedKeyPress("Ctrl a".parse().unwrap()),
        Event::UserAction(wrapped(Action::Copy), client, None, None),
        Event::ActionComplete(wrapped(Action::Copy), Some(pane), context.clone()),
        Event::CwdChanged(pane, "/work".into(), vec![client]),
        Event::AvailableLayoutInfo(vec![], vec![]),
        Event::PluginConfigurationChanged(context.clone()),
        Event::HighlightClicked {
            pane_id: pane,
            pattern: "p".into(),
            matched_string: "p".into(),
            context: context.clone(),
        },
        Event::ContextMenuRequested(Default::default()),
        Event::ContextMenuItemSelected {
            label: "item".into(),
            item_context: context.clone(),
            context: Default::default(),
        },
        Event::InitialKeybinds(vec![]),
        Event::HostTerminalThemeChanged(HostTerminalThemeMode::Light),
        Event::HintText(Default::default()),
        Event::ActivePaneScroll(Some((1, 2))),
        crate::event_tests::changed(vec![255], vec![]),
        Event::ModifiersHeld {
            modifiers: Default::default(),
            is_live: true,
        },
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
        let kind = EventType::from(&event);
        assert!(seen.insert(kind), "duplicate {kind}");
        let expected = crate::decode_event(crate::encode_event(&event)?)?;
        round_trip(&event, &expected).with_context(|| kind.to_string())?;
        for worker in [false, true] {
            let id = messages::event_id(kind, worker);
            let revised = matches!(
                kind,
                EventType::PaneUpdate | EventType::AgentProvidersChanged
            )
            .then_some(&older);
            for codec in std::iter::once(&individual).chain(revised) {
                let frame = codec.encode_host(&delivery(event.clone(), worker))?;
                assert_eq!(&frame[6..8], &id.to_be_bytes());
                golden(&frame);
                assert_eq!(
                    codec.decode_host(&frame[4..])?,
                    delivery(expected.clone(), worker)
                );
            }
        }
    }
    for kind in EventType::iter() {
        assert!(seen.contains(&kind), "missing event {kind}");
    }
    Ok(())
}

#[test]
fn postcard_provider_layout_has_no_skills_directory() -> Result<()> {
    use yinz_types::agent::provider::{AgentProvider, AgentSkillsDirectory};
    let changed = |skills| {
        let provider = AgentProvider {
            kind: "demo".into(),
            skills,
            ..Default::default()
        };
        delivery(Event::AgentProvidersChanged(vec![provider]), true)
    };
    for revision in [6, 7] {
        let codec = Codec::Postcard(negotiate_revision(20, revision));
        let declared = codec.encode_host(&changed(Some(AgentSkillsDirectory {
            path: "demo/skills".into(),
            ..Default::default()
        })))?;
        assert_eq!(declared, codec.encode_host(&changed(None))?);
        assert_eq!(codec.decode_host(&declared[4..])?, changed(None));
    }
    Ok(())
}

#[test]
fn nonfinite_timer_events_fail_in_both_directions() -> Result<()> {
    let codec = Codec::Postcard(negotiate_revision(20, 6));
    let timer = |n| {
        delivery(
            Event::Timer(yinz_types::units::FractionalSeconds::new(n)),
            true,
        )
    };
    assert!(codec.encode_host(&timer(f64::INFINITY)).is_err());
    let mut frame = codec.encode_host(&timer(0.0))?;
    assert_eq!(frame.pop(), Some(0));
    frame.extend_from_slice(::postcard::to_slice(&f64::NAN.to_bits(), &mut [0; 10])?);
    assert!(codec.decode_host(&frame[4..]).is_err());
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

#[test]
fn postcard_inventory_every_action_kind_has_an_independent_golden_tag_and_round_trips() -> Result<()>
{
    use strum::IntoEnumIterator;
    use yinz_types::input::actions::ActionKind;
    let mut tags = BTreeMap::new();
    let mut used = std::collections::BTreeSet::new();
    for line in include_str!("actions.hex").lines() {
        let (hex, name) = line.split_once(' ').unwrap();
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect::<Vec<_>>();
        assert!(used.insert(bytes.clone()));
        assert!(tags.insert(name, bytes).is_none());
    }
    assert_eq!(tags.len(), ActionKind::iter().count());
    let codec = Codec::Postcard(negotiate_revision(6, 5));
    for action in Action::iter() {
        let kind = format!("{:?}", ActionKind::from(&action));
        let tag = tags.remove(kind.as_str()).unwrap();
        let update = delivery(Event::UserAction(action, 7.into(), None, None), false);
        let frame = codec.encode_host(&update).with_context(|| kind.clone())?;
        // The fixed Call fixture takes seven bytes, followed by UserAction.
        assert_eq!(frame[BODY + 7], 5);
        assert!(frame[BODY + 8..].starts_with(&tag), "{kind}");
        assert_eq!(codec.decode_host(&frame[4..])?, update, "{kind}");
    }
    assert!(tags.is_empty());
    for e in REGISTRY.iter() {
        assert_eq!(
            e.layout.contains("ActionV1<"),
            matches!((e.id, e.revision), (2, 3..=5) | (6 | 20, 5..=7))
        );
    }
    Ok(())
}

fn wrapped(action: Action) -> Action {
    Action::SkipConfirm {
        action: Box::new(action),
    }
}

#[test]
fn initial_keybinds_preserve_action_sequences_without_spare_action_slots() -> Result<()> {
    use crate::postcard::wire::Project;
    use yinz_types::data::InputMode;

    // Each bar keeps hundreds of these vectors. Even a single action is large
    // enough to contain a whole tab layout.
    let bindings = vec![
        (InputMode::Locked, vec![]),
        (
            InputMode::Normal,
            vec![
                ("Alt x".parse().unwrap(), vec![]),
                ("Alt y".parse().unwrap(), vec![Action::NextSwapLayout]),
                (
                    "Alt z".parse().unwrap(),
                    vec![Action::Copy, wrapped(Action::Quit)],
                ),
            ],
        ),
    ];
    let projected = BindingsV1::project(&bindings)?;
    for (_, actions) in &projected[1].1 {
        assert_eq!(actions.capacity(), actions.len());
    }
    for codec in [
        messages(|_, _| true)?,
        Codec::Postcard(negotiate_revision(6, 5)),
    ] {
        for worker in [false, true] {
            let input = delivery(Event::InitialKeybinds(bindings.clone()), worker);
            let frame = codec.encode_host(&input)?;
            let decoded = codec.decode_host(&frame[HEADER_LEN..])?;
            assert_eq!(decoded, input);
            let HostMessage::Call(call) = decoded else {
                panic!()
            };
            let (Operation::ParentUpdate { event } | Operation::WorkerEvent { event }) =
                call.operation
            else {
                panic!("expected typed event")
            };
            let Event::InitialKeybinds(keys) = *event else {
                panic!()
            };
            for (_, actions) in &keys[1].1 {
                assert_eq!(actions.capacity(), actions.len());
            }
        }
    }
    Ok(())
}

#[test]
fn postcard_inventory_nested_actions_follow_sdk_visibility_and_each_delivery_revision() -> Result<()>
{
    use yinz_types::data::{InputMode, ModeInfo};
    let new = wrapped(wrapped(Action::OpenSessions));
    let older = crate::withheld_action_kinds(|release| release != "0.1.3");
    let mode = |slot: Action, mode| ModeInfo {
        mode,
        over_ssh: Some(mode == InputMode::Locked),
        keybinds: vec![
            (
                InputMode::Locked,
                vec![
                    (
                        "Alt x".parse().unwrap(),
                        vec![Action::Copy, slot, Action::Quit],
                    ),
                    ("Alt y".parse().unwrap(), vec![Action::NoOp]),
                ],
            ),
            (InputMode::Normal, vec![]),
        ],
        ..Default::default()
    };
    for worker in [false, true] {
        let codec = Codec::Postcard(negotiate_revision(if worker { 6 } else { 20 }, 4));
        for (withheld, visible) in [(older.as_slice(), Action::NoOp), (&[][..], new.clone())] {
            let events = |action: Action| {
                [
                    Event::ModeUpdate(mode(action.clone(), InputMode::Normal)),
                    Event::ModeUpdate(mode(action.clone(), InputMode::Locked)),
                    Event::InitialKeybinds(mode(action.clone(), InputMode::Locked).keybinds),
                    Event::UserAction(
                        action.clone(),
                        7.into(),
                        Some(TerminalId::new(2)),
                        Some(3.into()),
                    ),
                    Event::ActionComplete(
                        action,
                        Some(PaneId::default()),
                        [("k".into(), "v".into())].into(),
                    ),
                ]
            };
            for (input, expected) in events(new.clone()).into_iter().zip(events(visible)) {
                let event = crate::withhold_actions(&input, withheld);
                let bytes = codec.encode_host(&delivery(event.clone().into_owned(), worker))?;
                assert_eq!(bytes[9], 7);
                assert_eq!(
                    codec.decode_host(&bytes[4..])?,
                    delivery(expected.clone(), worker)
                );
                let old = codec.encode_host(&delivery(event.into_owned(), !worker))?;
                assert_eq!(old[9], 4);
                let HostMessage::Call(call) = codec.decode_host(&old[4..])? else {
                    panic!()
                };
                let (Operation::Update(e) | Operation::Event(e)) = call.operation else {
                    panic!()
                };
                assert_eq!(crate::decode_event(e.event)?, expected);
            }
        }
    }
    Ok(())
}

#[test]
fn action_bounds_are_checked_in_both_directions() -> Result<()> {
    let codec = Codec::Postcard(negotiate_revision(6, 5));
    let event = |action| {
        delivery(
            Event::ActionComplete(action, None, Default::default()),
            false,
        )
    };
    let mut action = Action::Copy;
    for _ in 0..MAX_ACTION_WRAPPERS {
        action = wrapped(action);
    }
    let mut frame = codec.encode_host(&event(action.clone()))?;
    assert_eq!(codec.decode_host(&frame[4..])?, event(action.clone()));
    assert!(codec.encode_host(&event(wrapped(action))).is_err());
    frame.splice(BODY + 8..BODY + 8, [0x94, 1]);
    assert!(codec.decode_host(&frame[4..]).is_err());
    let mut invalid = codec.encode_host(&event(Action::Copy))?;
    invalid[BODY + 8] = 0;
    assert!(codec.decode_host(&invalid[4..]).is_err());
    let bytes = vec![255; MAX_JSON + 1];
    let update = event(wrapped(Action::Write {
        key_with_modifier: Some("Ctrl a".parse().unwrap()),
        bytes,
        is_kitty_keyboard_protocol: true,
    }));
    let frame = codec.encode_host(&update)?;
    assert_eq!(codec.decode_host(&frame[4..])?, update);
    Ok(())
}

#[test]
fn typed_action_projections_match_guarded_guest_views() -> Result<()> {
    use crate::event_tests::{action_events, projected_actions};
    for (input, expected) in projected_actions() {
        for (e, projected) in action_events(&input)
            .into_iter()
            .zip(action_events(&expected))
        {
            for worker in [false, true] {
                let codec = Codec::Postcard(negotiate_revision(6, 5));
                let frame = codec.encode_host(&delivery(e.clone(), worker))?;
                assert_eq!(
                    codec.decode_host(&frame[4..])?,
                    delivery(projected.clone(), worker)
                );
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn unreadable_mode_paths_are_lossy_and_only_the_bad_action_is_hidden() -> Result<()> {
    use std::os::unix::ffi::OsStringExt;
    let bad = std::path::PathBuf::from(std::ffi::OsString::from_vec(vec![b'/', 255]));
    let action = wrapped(Action::SwitchSession {
        name: "other".into(),
        tab_position: None,
        pane_id: None,
        layout: None,
        cwd: Some(bad.clone()),
    });
    let codec = Codec::Postcard(negotiate_revision(20, 5));
    for mut event in crate::event_tests::action_events(&action) {
        if let Event::ModeUpdate(mode) = &mut event {
            mode.shell = Some(bad.clone());
            mode.editor = Some(bad.clone());
        }
        let guest = crate::decode_event(crate::encode_event(&event)?)?;
        let frame = codec.encode_host(&delivery(event, true))?;
        assert_eq!(codec.decode_host(&frame[4..])?, delivery(guest, true));
    }
    Ok(())
}

#[test]
fn raw_delivery_hides_the_entire_unknown_wrapper_and_preserves_neighbors() -> Result<()> {
    let action = wrapped(Action::Copy);
    for (input, expected) in crate::event_tests::action_events(&action)
        .into_iter()
        .zip(crate::event_tests::action_events(&Action::NoOp))
    {
        let json = crate::encode_event(&input)?
            .to_string()
            .replace(r#""action":"Copy""#, r#""action":"Future""#);
        for worker in [false, true] {
            let codec = Codec::Postcard(negotiate_revision(6, 5));
            let mut msg = delivery(input.clone(), worker);
            let HostMessage::Call(call) = &mut msg else {
                panic!()
            };
            let e = v1::Event {
                event: serde_json::from_str(&json)?,
            };
            call.operation = if worker {
                Operation::Event(e)
            } else {
                Operation::Update(e)
            };
            let bytes = codec.encode_host(&msg)?;
            assert_eq!(
                codec.decode_host(&bytes[4..])?,
                delivery(expected.clone(), worker)
            );
        }
    }
    Ok(())
}

#[test]
fn action_payloads_preserve_launch_configuration_agent_and_session_targets() -> Result<()> {
    use yinz_types::{
        data::LayoutInfo,
        input::{
            git_plugin::{GitPlugin, GitRevision},
            layout::{PluginAlias, RunPlugin, RunPluginLocation, RunPluginOrAlias},
        },
        internal_ids::{TabId, TabNumber},
    };
    let mut plugin = RunPlugin {
        location: RunPluginLocation::Git(GitPlugin {
            repo: "/tmp/local".into(),
            entrypoint: "plugin.kdl".into(),
            revision: Some(GitRevision::Branch("dev".into())),
        }),
        initial_cwd: Some("/tmp".into()),
        ..Default::default()
    };
    plugin
        .configuration
        .insert("name", "preserve this launch key");
    let plugin = RunPluginOrAlias::Alias(PluginAlias {
        name: "launch".into(),
        configuration: None,
        initial_cwd: None,
        run_plugin: Some(plugin),
    });
    let pane_id = PaneId::Plugin(PluginId::new(42));
    let codec = Codec::Postcard(negotiate_revision(6, 5));
    for action in [
        Action::LaunchPlugin {
            plugin,
            should_float: true,
            should_open_in_place: false,
            close_replaced_pane: true,
            skip_cache: true,
            cwd: Some("/work".into()),
            no_focus: true,
            tab_id: Some(TabId::new(8)),
        },
        Action::SetPaneAgent {
            pane_id,
            agent: Some(serde_json::from_value(
                v1::json!({"kind":"test","state":"Waiting","session_id":"s","run_id":"r"}),
            )?),
        },
        Action::SwitchSession {
            name: "other".into(),
            tab_position: Some(TabNumber::new(3)),
            pane_id: Some(pane_id),
            layout: Some(LayoutInfo::BuiltIn("compact".into())),
            cwd: Some("/tmp".into()),
        },
    ] {
        let event = Event::UserAction(wrapped(action), 7.into(), None, None);
        let frame = codec.encode_host(&delivery(event.clone(), false))?;
        let HostMessage::Call(v1::Call {
            operation: Operation::ParentUpdate { event: decoded },
            ..
        }) = codec.decode_host(&frame[4..])?
        else {
            panic!()
        };
        // Plugin alias equality ignores part of the resolved launch state.
        assert_eq!(crate::encode_event(&decoded)?, crate::encode_event(&event)?);
    }
    Ok(())
}

#[test]
fn changed_rows_use_native_buffers_and_independent_role_revisions() -> Result<()> {
    let mut event = crate::event_tests::changed(vec![255, 0, 128], vec![]);
    let Event::PluginDataChanged { truncated, .. } = &mut event else {
        panic!()
    };
    *truncated = false; // Independent of rows.truncated.
    let json = crate::encode_event(&event)?;
    for (worker, other_id) in [(false, 20), (true, 6)] {
        let codec = Codec::Postcard(negotiate_revision(other_id, 5));
        let native = delivery(event.clone(), worker);
        let frame = codec.encode_host(&native)?;
        assert_eq!(frame[9], 7);
        assert!(frame.windows(3).any(|b| b == [255, 0, 128]));
        assert_eq!(codec.decode_host(&frame[4..])?, native);
        let mut raw = native.clone();
        let HostMessage::Call(c) = &mut raw else {
            panic!()
        };
        let raw_event = v1::Event {
            event: json.clone(),
        };
        c.operation = if worker {
            Operation::Event(raw_event)
        } else {
            Operation::Update(raw_event)
        };
        assert_eq!(codec.encode_host(&raw)?, frame);
        let older = codec.encode_host(&delivery(event.clone(), !worker))?;
        assert_eq!(older[9], 5);
        let HostMessage::Call(c) = codec.decode_host(&older[4..])? else {
            panic!()
        };
        let (Operation::Update(e) | Operation::Event(e)) = c.operation else {
            panic!()
        };
        assert_eq!(e.event, json);
    }
    Ok(())
}

#[test]
fn watch_event_budget_spans_all_rows_on_encode_and_decode() -> Result<()> {
    let codec = Codec::Postcard(negotiate_revision(6, 6));
    let change = |n| {
        delivery(
            crate::event_tests::changed(vec![255; MAX_BYTES - 1], vec![128; n]),
            false,
        )
    };
    assert!(codec.encode_host(&change(2)).is_err());
    let mut frame = codec.encode_host(&change(1))?;
    let end = frame.len();
    assert_eq!(&frame[end - 6..], &[1, 128, 1, 1, 10, 1]);
    frame[end - 6] = 2;
    frame.insert(end - 4, 128);
    let error = codec.decode_host(&frame[4..]).unwrap_err();
    assert!(format!("{error:#}").contains("aggregate blob limit"));
    Ok(())
}

#[test]
fn postcard_inventory_mixed_updates_and_omissions_are_role_local() -> Result<()> {
    let full = messages(|_, _| true)?;
    let old = messages(|id, rev| (id != 105 || rev == 1) && id != 309 && id != 32)?;
    let panes = delivery(Event::PaneUpdate(manifest(true)), false);
    let worker = delivery(Event::PaneUpdate(manifest(true)), true);
    assert!(format!("{:#}", old.encode_host(&panes).unwrap_err()).contains("display_title"));
    assert!(old.decode_host(&full.encode_host(&panes)?[4..]).is_err());
    assert_eq!(old.decode_host(&old.encode_host(&worker)?[4..])?, worker);
    let timer = Event::Timer(yinz_types::units::FractionalSeconds::new(0.25));
    let parent = delivery(timer.clone(), false);
    assert_eq!(old.decode_host(&old.encode_host(&parent)?[4..])?, parent);
    let omitted = delivery(timer, true);
    let mut render = parent;
    let HostMessage::Call(call) = &mut render else {
        panic!()
    };
    call.operation = Operation::Render(v1::Render {
        rows: 12,
        columns: 80,
    });
    for message in [omitted, render] {
        assert!(old.encode_host(&message).is_err());
        assert!(old.decode_host(&full.encode_host(&message)?[4..]).is_err());
    }
    // The tag must agree with the independently negotiated envelope ID.
    let mut forged = full.encode_host(&delivery(Event::InputReceived, false))?;
    forged[7] = 113; // Visible
    assert!(full.decode_host(&forged[4..]).is_err());
    Ok(())
}
