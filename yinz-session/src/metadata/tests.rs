use super::*;
use yinz_types::data::{PaneInfoFocus, PaneInfoGeometry, PaneInfoProcess, PaneInfoRect};
use yinz_types::internal_ids::TabId;
use yinz_types::internal_ids::TabPosition;

#[test]
fn client_history_preserves_boundaries_and_rejects_narrowing() {
    for value in [0, 65_536, u32::MAX] {
        let session = SessionInfo {
            tab_history: BTreeMap::from([(
                ClientId::new(value),
                vec![TabId::new(0), TabId::new(1)],
            )]),
            pane_history: BTreeMap::from([(ClientId::new(value), vec![PaneId::default()])]),
            ..Default::default()
        };
        let encoded = crate::metadata::session_info::to_string(&session).unwrap();
        let decoded = crate::metadata::session_info::from_string(
            &encoded,
            &yinz_types::internal_ids::SessionName::new("another session"),
        )
        .unwrap();
        assert_eq!(decoded.tab_history, session.tab_history);
        assert_eq!(decoded.pane_history, session.pane_history);
        for invalid in [-1_i64, 4_294_967_296, i64::MAX] {
            let invalid = encoded.replace(&format!("id {value}"), &format!("id {invalid}"));
            assert!(crate::metadata::session_info::from_string(
                &invalid,
                &yinz_types::internal_ids::SessionName::new("another session")
            )
            .is_err());
        }
    }
}

#[test]
fn serialize_and_deserialize_session_info() {
    let session_info = SessionInfo::default();
    let serialized = crate::metadata::session_info::to_string(&session_info).unwrap();
    let deserealized = crate::metadata::session_info::from_string(
        &serialized,
        &yinz_types::internal_ids::SessionName::new("not this session"),
    )
    .unwrap();
    assert_eq!(session_info, deserealized);
    insta::assert_snapshot!(serialized);
}

#[test]
fn serialize_and_deserialize_session_info_with_data() {
    let panes_list = vec![
        PaneInfo {
            multipane: None,
            pane_tabs: None,
            id: yinz_types::pane_id::PaneId::from_legacy(1, false),
            title: "pane 1".to_owned(),
            display_title: None,
            index_in_pane_group: Default::default(), // we don't serialize this
            metadata: Default::default(),
            default_fg: None,
            default_bg: None,
            geometry: PaneInfoGeometry {
                outer: PaneInfoRect {
                    x: yinz_types::position::Column::new(0),
                    y: yinz_types::position::Row::new(0),
                    rows: yinz_types::position::RowCount::new(5),
                    columns: yinz_types::position::ColumnCount::new(22),
                },
                content: PaneInfoRect {
                    x: yinz_types::position::Column::new(1),
                    y: yinz_types::position::Row::new(1),
                    rows: yinz_types::position::RowCount::new(4),
                    columns: yinz_types::position::ColumnCount::new(21),
                },
                cursor: Some((0, 0).into()),
            },
            focus: PaneInfoFocus {
                is_focused: true,
                is_fullscreen: true,
                is_floating: false,
                is_suppressed: false,
                is_stack_list_member: true,
                is_selectable: true,
            },
            process: PaneInfoProcess {
                host: None,
                target: Default::default(),
                agent: None,
                program_status: Default::default(),
                exited: false,
                exit_status: None,
                restart_error: None,
                last_agent_session_id: None,
                process_serial: None,
                agent_settings: Default::default(),
                session_usage: None,
                last_hook_at_ms: None,
                is_held: false,
                terminal_command: Some("foo".to_owned()),
                plugin_url: None,
                cwd: Some("/work/agent".to_owned()),
            },
        },
        PaneInfo {
            multipane: None,
            pane_tabs: None,
            id: yinz_types::pane_id::PaneId::from_legacy(1, true),
            title: "pane 1".to_owned(),
            display_title: None,
            index_in_pane_group: Default::default(), // we don't serialize this
            metadata: Default::default(),
            default_fg: None,
            default_bg: None,
            geometry: PaneInfoGeometry {
                outer: PaneInfoRect {
                    x: yinz_types::position::Column::new(0),
                    y: yinz_types::position::Row::new(0),
                    rows: yinz_types::position::RowCount::new(5),
                    columns: yinz_types::position::ColumnCount::new(22),
                },
                content: PaneInfoRect {
                    x: yinz_types::position::Column::new(1),
                    y: yinz_types::position::Row::new(1),
                    rows: yinz_types::position::RowCount::new(4),
                    columns: yinz_types::position::ColumnCount::new(21),
                },
                cursor: Some((0, 0).into()),
            },
            focus: PaneInfoFocus {
                is_focused: true,
                is_fullscreen: true,
                is_floating: false,
                is_suppressed: false,
                is_stack_list_member: false,
                is_selectable: true,
            },
            process: PaneInfoProcess {
                host: None,
                target: Default::default(),
                agent: None,
                program_status: Default::default(),
                exited: false,
                exit_status: None,
                restart_error: None,
                last_agent_session_id: None,
                process_serial: None,
                agent_settings: Default::default(),
                session_usage: None,
                last_hook_at_ms: None,
                is_held: false,
                terminal_command: None,
                plugin_url: Some("i_am_a_fake_plugin".to_owned()),
                cwd: None,
            },
        },
    ];
    let mut panes = HashMap::new();
    panes.insert(TabPosition::new(0), panes_list);
    let session_info = SessionInfo {
        name: "my session name".to_owned().into(),
        tabs: vec![
            TabInfo {
                group: None,
                position: TabPosition::new(0),
                name: "tab 1".to_owned(),
                title: None,
                active: true,
                focus_history_rank: None,
                panes_to_hide: 1,
                is_fullscreen_active: true,
                is_sync_panes_active: false,
                are_floating_panes_visible: true,
                other_focused_clients: vec![
                    yinz_types::data::ClientId::new(2),
                    yinz_types::data::ClientId::new(3),
                ],
                other_focused_client_slots: vec![],
                active_swap_layout_name: Some("BASE".to_owned()),
                is_swap_layout_dirty: true,
                viewport_rows: yinz_types::position::RowCount::new(10),
                viewport_columns: yinz_types::position::ColumnCount::new(10),
                display_area_rows: yinz_types::position::RowCount::new(10),
                display_area_columns: yinz_types::position::ColumnCount::new(10),
                selectable_tiled_panes_count: 10,
                selectable_floating_panes_count: 10,
                tab_id: TabId::new(0),
                incarnation: Some("tab-0-lifetime".to_owned()),
                is_flashing_bell: false,
                has_bell_notification: false,
            },
            TabInfo {
                group: None,
                position: TabPosition::new(1),
                name: "tab 2".to_owned(),
                title: None,
                active: true,
                focus_history_rank: None,
                panes_to_hide: 0,
                is_fullscreen_active: false,
                is_sync_panes_active: true,
                are_floating_panes_visible: true,
                other_focused_clients: vec![
                    yinz_types::data::ClientId::new(2),
                    yinz_types::data::ClientId::new(3),
                ],
                other_focused_client_slots: vec![],
                active_swap_layout_name: None,
                is_swap_layout_dirty: false,
                viewport_rows: yinz_types::position::RowCount::new(10),
                viewport_columns: yinz_types::position::ColumnCount::new(10),
                display_area_rows: yinz_types::position::RowCount::new(10),
                display_area_columns: yinz_types::position::ColumnCount::new(10),
                selectable_tiled_panes_count: 10,
                selectable_floating_panes_count: 10,
                tab_id: TabId::new(1),
                incarnation: None,
                is_flashing_bell: false,
                has_bell_notification: false,
            },
        ],
        panes: PaneManifest { panes },
        connected_clients: 2,
        is_current_session: false,
        available_layouts: vec![
            LayoutInfo::File("layout1".to_owned(), LayoutMetadata::default()),
            LayoutInfo::BuiltIn("layout2".to_owned()),
            LayoutInfo::File("layout3".to_owned(), LayoutMetadata::default()),
        ],
        plugins: Default::default(),
        tab_history: Default::default(),
        pane_history: Default::default(),
        web_peer_instance: None,
        agent_finished_at_us: Default::default(),
        host_id: None,
        creation_time: Duration::from_secs(300),
    };
    let serialized = crate::metadata::session_info::to_string(&session_info).unwrap();
    let deserealized = crate::metadata::session_info::from_string(
        &serialized,
        &yinz_types::internal_ids::SessionName::new("not this session"),
    )
    .unwrap();
    assert_eq!(session_info, deserealized);
    insta::assert_snapshot!(serialized);
}

#[test]
fn agent_finishes_are_private_to_checkpoints() {
    let mut session = SessionInfo::new("peer".into());
    let serving = "serving".into();
    let legacy = super::session_info::to_string(&session).unwrap();
    assert!(!legacy.contains("agent_finished_at_us"));
    assert_eq!(
        super::session_info::from_string(&legacy, &serving).unwrap(),
        session
    );

    session.agent_finished_at_us = BTreeMap::from([
        (PaneId::from_legacy(1, false), 1_800_000_000_000_001),
        (PaneId::from_legacy(1, true), 1_800_000_000_000_002),
    ]);
    let checkpoint = super::session_info::to_string(&session).unwrap();
    assert_eq!(
        super::session_info::from_string(&checkpoint, &serving).unwrap(),
        session
    );
    assert!(serde_json::to_value(&session)
        .unwrap()
        .get("agent_finished_at_us")
        .is_none());
}

#[test]
fn web_peer_checkpoint_instance_roundtrips_and_is_private() {
    let mut session = SessionInfo::new("before".into());
    let instance = "c0a3c5f4-91b9-46be-8047-357cefe5e030";
    session.web_peer_instance = Some(instance.into());
    let serving = "serving".into();
    for name in ["before", "after"] {
        session.name = name.into();
        let checkpoint = super::session_info::to_string(&session).unwrap();
        let read = super::session_info::from_string(&checkpoint, &serving).unwrap();
        assert_eq!(read, session);
        for bad in ["invalid", "00000000-0000-0000-0000-000000000000"] {
            let malformed = checkpoint.replace(instance, bad);
            let read = super::session_info::from_string(&malformed, &serving).unwrap();
            assert!(read.web_peer_instance.is_none());
        }
    }
    let event = serde_json::to_value(&session).unwrap();
    assert!(event.get("web_peer_instance").is_none());
    session.web_peer_instance = None;
    let legacy = super::session_info::to_string(&session).unwrap();
    assert!(!legacy.contains("web_peer_instance"));
    assert_eq!(
        super::session_info::from_string(&legacy, &serving).unwrap(),
        session
    );
}

#[test]
fn pane_identity_checks_kdl_range() {
    let pane = PaneInfo::default();
    let encoded = crate::metadata::pane_info::encode_to_kdl(&pane)
        .unwrap()
        .to_string();
    for id in [-1_i64, i64::from(u32::MAX) + 1, i64::MAX] {
        let document = encoded
            .replacen("id 0", &format!("id {id}"), 1)
            .parse()
            .unwrap();
        assert!(crate::metadata::pane_info::decode_from_kdl(&document).is_err());
    }
}

#[test]
fn tab_identity_checks_kdl_range() {
    let mut session = SessionInfo {
        tabs: vec![TabInfo::default()],
        tab_history: BTreeMap::from([(ClientId::new(1), vec![TabId::new(0)])]),
        ..Default::default()
    };
    let encoded = crate::metadata::session_info::to_string(&session).unwrap();
    assert!(crate::metadata::session_info::from_string(
        &encoded.replace("tab_id 0", "tab_id -1"),
        &yinz_types::internal_ids::SessionName::new("")
    )
    .is_err());
    assert!(crate::metadata::session_info::from_string(
        &encoded.replace("history 0", "history -1"),
        &yinz_types::internal_ids::SessionName::new("")
    )
    .is_err());
    if usize::BITS > i64::BITS - 1 {
        session.tabs[0].tab_id = TabId::new(usize::MAX);
        assert!(crate::metadata::session_info::to_string(&session).is_err());
        session.tabs.clear();
        session
            .tab_history
            .insert(ClientId::new(1), vec![TabId::new(usize::MAX)]);
        assert!(crate::metadata::session_info::to_string(&session).is_err());
    }
}

#[test]
fn manifest_coordinates_preserve_kdl_and_reject_out_of_range_values() {
    use yinz_types::position::{CellCoordinates, Column, ColumnCount, Row};
    let pane = PaneInfo {
        geometry: PaneInfoGeometry {
            outer: PaneInfoRect {
                x: Column::new(7),
                ..Default::default()
            },
            cursor: Some(CellCoordinates::new(Column::new(5), Row::new(3))),
            ..Default::default()
        },
        ..Default::default()
    };
    let encoded = pane_info::encode_to_kdl(&pane).unwrap().to_string();
    assert!(encoded.contains("pane_x 7"));
    assert!(encoded.contains("cursor_coordinates_in_pane 5 3"));
    let (_, decoded) = pane_info::decode_from_kdl(&encoded.parse().unwrap()).unwrap();
    assert_eq!(decoded.geometry.outer.x, pane.geometry.outer.x);
    assert_eq!(decoded.geometry.cursor, pane.geometry.cursor);
    for invalid in [
        encoded.replace("pane_x 7", "pane_x -1"),
        encoded.replace(
            "cursor_coordinates_in_pane 5 3",
            "cursor_coordinates_in_pane 5 -1",
        ),
    ] {
        assert!(pane_info::decode_from_kdl(&invalid.parse().unwrap()).is_err());
    }
    if usize::BITS == 64 {
        let pane = PaneInfo {
            geometry: PaneInfoGeometry {
                outer: PaneInfoRect {
                    columns: ColumnCount::new(usize::MAX),
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(pane_info::encode_to_kdl(&pane).is_err());
    }
}

#[test]
fn pane_metadata_round_trips_through_peer_session_info() {
    let pane = PaneInfo {
        metadata: [("yinz.issue".into(), serde_json::json!({"id": 42}))].into(),
        ..Default::default()
    };
    let kdl = pane_info::encode_to_kdl(&pane).unwrap();
    assert_eq!(
        pane_info::decode_from_kdl(&kdl).unwrap().1.metadata,
        pane.metadata
    );
}

#[test]
fn pane_display_title_round_trips_and_old_metadata_keeps_raw_title() {
    for display_title in [None, Some("host project:worktree: 界 shell".to_owned())] {
        let pane = PaneInfo {
            title: "shell".into(),
            display_title,
            ..Default::default()
        };
        let encoded = pane_info::encode_to_kdl(&pane).unwrap();
        assert_eq!(pane_info::decode_from_kdl(&encoded).unwrap().1, pane);
        let json = serde_json::to_value(&pane).unwrap();
        assert_eq!(
            serde_json::from_value::<PaneInfo>(json.clone()).unwrap(),
            pane
        );
        if pane.display_title.is_none() {
            assert!(!encoded.to_string().contains("display_title"));
            assert!(json.get("display_title").is_none());
        }
    }
}

#[test]
fn removed_supervisor_fields_do_not_prevent_loading_session_metadata() {
    let session = SessionInfo::new("legacy".into());
    let encoded = session_info::to_string(&session).unwrap();
    let legacy = format!(
        r#"{encoded}
mother 7
mother_supervision "{{\"state\":\"watching\",\"pending\":2,\"blockers\":1}}"
"#
    );
    let decoded = session_info::from_string(&legacy, &"current".into()).unwrap();
    assert_eq!(decoded, session);
    let mut json = serde_json::to_value(&session).unwrap();
    json["mother"] = serde_json::json!(7);
    json["mother_supervision"] =
        serde_json::json!({"state": "watching", "pending": 2, "blockers": 1});
    assert_eq!(
        serde_json::from_value::<SessionInfo>(json).unwrap(),
        session
    );
    let rewritten = session_info::to_string(&decoded).unwrap();
    assert!(!rewritten.contains("mother"));
}

#[test]
fn pane_hook_recency_survives_peer_metadata_and_is_optional_for_old_peers() {
    for stamp in [None, Some(123)] {
        let pane = PaneInfo {
            process: PaneInfoProcess {
                process_serial: Some(42),
                last_hook_at_ms: stamp,
                session_usage: stamp
                    .map(|_| serde_json::from_str(r#"{"total_tokens":42}"#).unwrap()),
                agent_settings: yinz_types::agent::AgentSettings::new(
                    stamp.map(|_| "sonnet"),
                    stamp.map(|_| "max"),
                ),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut session = SessionInfo::new("peer".into());
        session
            .panes
            .panes
            .insert(yinz_types::internal_ids::TabPosition::new(0), vec![pane]);
        let encoded = session_info::to_string(&session).unwrap();
        let decoded = session_info::from_string(&encoded, &"current".into()).unwrap();
        session.panes.panes.values_mut().next().unwrap()[0]
            .process
            .process_serial = None;
        assert_eq!(decoded.panes, session.panes);
        assert_eq!(encoded.contains("last_hook_at_ms"), stamp.is_some());
        assert_eq!(encoded.contains("agent_settings"), stamp.is_some());
    }
}

#[test]
fn live_peer_question_owner_survives_checkpoint() {
    use yinz_types::command::PaneTarget;
    use yinz_types::program_status::{ProgramState, ProgramStatusRecord, ProgramStatusView};

    let pane = PaneInfo {
        process: PaneInfoProcess {
            program_status: ProgramStatusView {
                current: Some(ProgramStatusRecord {
                    state: Some(ProgramState::Blocked),
                    ..Default::default()
                }),
                ..Default::default()
            },
            agent: Some(
                serde_json::from_value(serde_json::json!({
                    "kind": "claude", "state": "Busy", "session_id": "conversation",
                    "run_id": "archived-run", "wait_needs_a_person": true
                }))
                .unwrap(),
            ),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut session = SessionInfo::new("peer".into());
    session.host_id = Some("publisher".into());
    session.panes.panes.insert(
        TabPosition::new(0),
        vec![
            pane.clone(),
            PaneInfo {
                process: PaneInfoProcess {
                    target: PaneTarget::ssh("user@build-box").unwrap(),
                    host: Some("build-box".into()),
                    ..pane.clone().process
                },
                ..pane.clone()
            },
            PaneInfo {
                process: PaneInfoProcess {
                    target: PaneTarget::Bubblewrap {
                        root: "/workspace/primary checkout".into(),
                    },
                    ..pane.process
                },
                ..pane
            },
        ],
    );
    let encoded = session_info::to_string(&session).unwrap();
    let decoded = session_info::from_string(&encoded, &"serving".into()).unwrap();
    assert_eq!(decoded.panes, session.panes);
    assert_eq!(decoded.host_id, session.host_id);
    let peer = &decoded.panes.panes[&TabPosition::new(0)][0];
    let hook_state = peer.process.agent.as_ref().unwrap().state;
    assert_eq!(hook_state, yinz_types::agent::AgentState::Busy);
    assert_eq!(
        peer.process.program_status.agent_state(hook_state),
        yinz_types::agent::AgentState::Waiting
    );
    let legacy = encoded
        .lines()
        .filter(|line| {
            !matches!(
                line.split_whitespace().next(),
                Some("host" | "target" | "host_id" | "program_status")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let decoded = session_info::from_string(&legacy, &"serving".into()).unwrap();
    assert!(decoded.host_id.is_none());
    let panes = &decoded.panes.panes[&TabPosition::new(0)];
    assert_eq!(panes.len(), 3);
    assert!(panes
        .iter()
        .all(|pane| pane.process.program_status.is_empty()));
    assert!(panes
        .iter()
        .all(|pane| pane.process.host.is_none() && pane.process.target.is_local()));
}
