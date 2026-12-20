//! Native model API signatures and fixed serialized values.
use crate::{
    agent::{AgentInfo, AgentSource, AgentState},
    command::{CommandToRun, PaneTarget},
    geometry::{FloatingPaneCoordinates, PercentOrFixed, SplitSize},
    pane_size::{Dimension, PaneGeom, Size},
};

#[test]
fn native_plugin_api_signatures() {
    use crate::data::{MultiplayerColors, OriginatingPlugin, PaletteColor};
    use crate::internal_ids::{ClientId, PluginId};
    use crate::multiplayer::ColorSlot;
    use std::collections::BTreeMap;

    let _: fn(ColorSlot, MultiplayerColors) -> (PaletteColor, PaletteColor) = ColorSlot::colors;
    let _: fn(PluginId, ClientId, BTreeMap<String, String>) -> OriginatingPlugin =
        OriginatingPlugin::new;
}

#[test]
fn geometry_preserves_persisted_fields_and_rounding() {
    let json = r#"{"x":0,"y":1,"rows":{"constraint":{"Percent":33.0},"inner":1},"cols":{"constraint":{"Fixed":80},"inner":80},"stacked":0,"is_pinned":true,"logical_position":null}"#;
    let geom: PaneGeom = serde_json::from_str(json).unwrap();
    assert_eq!(serde_json::to_string(&geom).unwrap(), json);
    assert!(geom.is_pinned);
    assert_eq!(geom.stacked, Some(0));
    assert_eq!(geom.logical_position, None);
    assert_eq!(geom.rows, Dimension::percent(33.0));
    assert_eq!(geom.cols, Dimension::fixed(80));
    for value in [0, usize::MAX] {
        let json = format!(r#"{{"rows":{value},"cols":{value}}}"#);
        let size: Size = serde_json::from_str(&json).unwrap();
        assert_eq!(
            size,
            Size {
                rows: value,
                cols: value
            }
        );
        assert_eq!(serde_json::to_string(&size).unwrap(), json);
    }
    let json = r#"{"x":{"Percent":0},"y":{"Fixed":0},"width":{"Percent":100},"height":null,"pinned":false,"borderless":null}"#;
    let coordinates: FloatingPaneCoordinates = serde_json::from_str(json).unwrap();
    assert_eq!(serde_json::to_string(&coordinates).unwrap(), json);
    assert_eq!(PercentOrFixed::Percent(33).to_position(10), 4);
    assert_eq!(PercentOrFixed::Percent(33).to_fixed(10), 3);
    assert_eq!(SplitSize::Percent(33).to_fixed(10), 3);
    assert_eq!(
        "0%".parse::<PercentOrFixed>().unwrap(),
        PercentOrFixed::Percent(0)
    );
    assert!("0%".parse::<SplitSize>().is_err());
    assert!("101%".parse::<PercentOrFixed>().is_err());
}

#[test]
fn percent_parser_rejects_non_ascii_without_panicking() {
    // U+FF17 is a fullwidth digit. Both are wider in bytes than in characters.
    for invalid in ["\u{ff17}0%", "\u{e9}%", "8\u{e9}0%", "%", "-1%", "80 %"] {
        assert!(invalid.parse::<PercentOrFixed>().is_err(), "{invalid}");
        assert!(invalid.parse::<SplitSize>().is_err(), "{invalid}");
    }
    assert_eq!(
        "80%".parse::<PercentOrFixed>().unwrap(),
        PercentOrFixed::Percent(80)
    );
    assert_eq!("80%".parse::<SplitSize>().unwrap(), SplitSize::Percent(80));
    let coordinates = FloatingPaneCoordinates::new(
        None,
        Some("15%".into()),
        Some("\u{ff17}0%".into()),
        Some("\u{e9}%".into()),
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        coordinates,
        FloatingPaneCoordinates::default()
            .with_y_percent(15)
            .unwrap()
    );
}

#[test]
fn agent_records_preserve_defaults_and_explicit_waits() {
    let old: AgentInfo = serde_json::from_str(r#"{"kind":"codex","state":"Idle"}"#).unwrap();
    assert_eq!(old.source, AgentSource::Spawned);
    assert!(!old.is_waiting_on_a_person());
    let json = r#"{"kind":"codex","state":"Waiting","source":"Reported","detail":null,"waiting_on":"Continue?","wait_needs_a_person":true,"cwd":null,"session_id":"s","run_id":"r"}"#;
    let mut record: AgentInfo = serde_json::from_str(json).unwrap();
    assert_eq!(serde_json::to_string(&record).unwrap(), json);
    assert!(record.is_waiting_on_a_person());
    record.state = AgentState::Idle;
    assert!(!record.is_waiting_on_a_person());
}

#[test]
fn geometry_reports_rejected_operations_without_changing_dimensions() {
    let mut fixed = Dimension::fixed(80);
    assert!(fixed.reduce_by(10.0, 10).is_err());
    assert_eq!(fixed, Dimension::fixed(80));
    let mut percent = Dimension::percent(33.0);
    percent.set_inner(3);
    percent.reduce_by(13.0, 10).unwrap();
    assert_eq!(percent.as_percent(), Some(20.0));
    assert_eq!(percent.as_usize(), 0);
    let fixed = PaneGeom {
        rows: Dimension::fixed(1),
        cols: Dimension::fixed(1),
        ..Default::default()
    };
    let flexible = PaneGeom {
        rows: Dimension::percent(50.0),
        cols: Dimension::percent(50.0),
        ..Default::default()
    };
    assert!(fixed.combine_vertically_with(&flexible).is_none());
    assert!(flexible.combine_horizontally_with(&fixed).is_none());
    assert!(flexible
        .combine_vertically_with_many(&vec![flexible, fixed])
        .is_none());
    assert!(flexible
        .combine_horizontally_with_many(&vec![flexible, fixed])
        .is_none());
    assert!(flexible.combine_vertically_with_many(&vec![]).is_some());
    for value in [0, 100, 101, usize::MAX] {
        for result in [
            FloatingPaneCoordinates::default().with_x_percent(value),
            FloatingPaneCoordinates::default().with_y_percent(value),
            FloatingPaneCoordinates::default().with_width_percent(value),
            FloatingPaneCoordinates::default().with_height_percent(value),
        ] {
            assert_eq!(result.is_ok(), value <= 100);
        }
    }
}

#[test]
fn layout_diagnostic_keeps_its_serialized_fields() {
    use crate::data::LayoutParsingError;
    // KdlError's diagnostic source was never serialized. It remains separate from the payload.
    let json = r#"{"KdlError":{"kdl_error":{"error_message":"invalid layout","offset":9,"len":5,"help_message":null},"file_name":"layout.kdl","source_code":"layout { bad }"}}"#;
    let error: LayoutParsingError = serde_json::from_str(json).unwrap();
    assert_eq!(serde_json::to_string(&error).unwrap(), json);
}

#[test]
fn session_pane_selectors_keep_legacy_tuples() {
    use crate::data::ConnectToSession;
    use crate::input::actions::Action;
    use crate::pane_id::PaneId;
    for (value, pane) in [
        ("null", None),
        ("[0,false]", Some(PaneId::from_legacy(0, false))),
        (
            "[4294967295,true]",
            Some(PaneId::from_legacy(u32::MAX, true)),
        ),
    ] {
        let json = format!(
            r#"{{"name":"main","tab_position":null,"pane_id":{value},"layout":null,"cwd":null}}"#
        );
        let session: ConnectToSession = serde_json::from_str(&json).unwrap();
        assert_eq!(session.pane_id, pane);
        assert_eq!(serde_json::to_string(&session).unwrap(), json);
        let json = format!(r#"{{"SwitchSession":{json}}}"#);
        let action: Action = serde_json::from_str(&json).unwrap();
        assert_eq!(serde_json::to_string(&action).unwrap(), json);
    }
}

#[test]
fn pane_manifest_identity_keeps_flat_numeric_fields() {
    use crate::data::PaneInfo;
    use crate::pane_id::PaneId;
    for (id, is_plugin) in [(0, false), (u32::MAX, true)] {
        let pane = PaneInfo {
            id: PaneId::from_legacy(id, is_plugin),
            ..Default::default()
        };
        let mut value = serde_json::to_value(&pane).unwrap();
        assert_eq!(value["id"], id);
        assert_eq!(value["is_plugin"], is_plugin);
        assert_eq!(
            serde_json::from_value::<PaneInfo>(value.clone()).unwrap(),
            pane
        );
        for invalid in [serde_json::json!(-1), serde_json::json!(4294967296_u64)] {
            value["id"] = invalid;
            assert!(serde_json::from_value::<PaneInfo>(value.clone()).is_err());
        }
    }
}

#[test]
fn plugin_data_ids_and_revisions_preserve_signed_values_and_absent_guards() {
    use crate::internal_ids::{DataRevision, DataRowId};
    use crate::plugin_data::{ApplyReport, DataValue, Mutation, REV_ABSENT};
    let json = r#"{"rows_written":4,"rows_deleted":0,"ids":[-9223372036854775808,-1,0,9223372036854775807],"per_mutation":[1,1,1,1]}"#;
    let report: ApplyReport = serde_json::from_str(json).unwrap();
    assert_eq!(report.ids, [i64::MIN, -1, 0, i64::MAX].map(DataRowId::new));
    assert_eq!(serde_json::to_string(&report).unwrap(), json);
    let guard = Mutation::put("item")
        .uid("a")
        .set("text", "x")
        .expect_absent()
        .build();
    let json =
        r#"{"Put":{"entity":"item","uid":"a","values":[["text",{"Text":"x"}]],"expect_rev":0}}"#;
    assert_eq!(serde_json::to_string(&guard).unwrap(), json);
    assert_eq!(serde_json::from_str::<Mutation>(json).unwrap(), guard);
    assert_eq!(REV_ABSENT, DataRevision::new(0));
    assert_eq!(DataValue::from(DataRevision::new(7)), DataValue::Int(7));
    assert_eq!(DataValue::from(DataRowId::new(7)), DataValue::Int(7));
    assert!(DataRowId::try_from(u64::MAX).is_err());
    assert!(DataRevision::try_from(u64::MAX).is_err());
}

#[test]
fn session_names_preserve_strings_and_map_keys() {
    use crate::internal_ids::SessionName;
    use std::collections::BTreeMap;

    for raw in ["", "main", "日本語", "a/b"] {
        // Construction does not move the creation/rename validation boundary.
        let name: SessionName = raw.parse().unwrap();
        assert_eq!(name.as_str(), raw);
        assert_eq!(name.to_string(), raw);
        assert_eq!(serde_json::to_value(&name).unwrap(), raw);
        assert_eq!(name.into_string(), raw);
    }
    let json = r#"{"main":1}"#;
    let names: BTreeMap<SessionName, u32> = serde_json::from_str(json).unwrap();
    assert_eq!(names.get("main"), Some(&1));
    assert_eq!(serde_json::to_string(&names).unwrap(), json);
    let json = r#"{"RenameSession":{"name":"main"}}"#;
    let action: crate::input::actions::Action = serde_json::from_str(json).unwrap();
    assert_eq!(serde_json::to_string(&action).unwrap(), json);
}

#[test]
fn pane_tabs_cwd_propagation_tolerates_invalid_selection() {
    use crate::input::layout::{
        FloatingPaneLayout, PluginAlias, Run, RunPluginOrAlias, TiledPaneLayout,
    };
    use crate::pane_tabs::{PaneTabDescriptor, PaneTabsLayout};
    use std::path::Path;

    for tabs in [
        vec![],
        vec![PaneTabDescriptor {
            metadata: Default::default(),
            label: "First".into(),
            location: "yinz:strider".into(),
            configuration: Default::default(),
            initial_cwd: None,
        }],
    ] {
        let pane_tabs = Some(PaneTabsLayout {
            active: tabs.len(),
            tabs,
        });
        let run = Some(Run::Plugin(RunPluginOrAlias::Alias(PluginAlias::new(
            "strider", &None, None,
        ))));
        let mut tiled = TiledPaneLayout {
            pane_tabs: pane_tabs.clone(),
            run: run.clone(),
            ..Default::default()
        };
        tiled.add_cwd_to_layout(Path::new("/tmp/origin"));
        let mut floating = FloatingPaneLayout {
            pane_tabs,
            run,
            ..Default::default()
        };
        floating.add_cwd_to_layout(Path::new("/tmp/origin"));
        for tabs in [tiled.pane_tabs.unwrap(), floating.pane_tabs.unwrap()] {
            assert!(tabs
                .tabs
                .iter()
                .all(|tab| tab.initial_cwd.as_deref() == Some(Path::new("/tmp/origin"))));
        }
    }
}

#[test]
fn command_targets_preserve_legacy_input_and_canonical_output() {
    let command: CommandToRun =
        serde_json::from_str(r#"{"path":"sh","remote_host":"build","remote_default_shell":true}"#)
            .unwrap();
    assert_eq!(
        command.target,
        PaneTarget::Ssh {
            host: "build".into()
        }
    );
    let json = r#"{"path":"sh","args":[],"cwd":null,"target":{"Ssh":{"host":"build"}},"remote_default_shell":true}"#;
    assert_eq!(serde_json::to_string(&command).unwrap(), json);
    assert_eq!(serde_json::from_str::<CommandToRun>(json).unwrap(), command);
    assert!(serde_json::from_str::<CommandToRun>(r#"{"path":"sh","remote_host":" "}"#).is_err());
}

#[test]
fn commands_reject_retired_vm_fields_even_with_an_explicit_local_target() {
    for target in [serde_json::Value::Null, serde_json::json!("Local")] {
        let mut input = serde_json::json!({"path":"sh", "target":target});
        assert_eq!(
            serde_json::from_value::<CommandToRun>(input.clone())
                .unwrap()
                .target,
            PaneTarget::Local
        );
        for value in [serde_json::Value::Null, serde_json::json!("vm")] {
            input["firecracker_vm"] = value;
            let error = serde_json::from_value::<CommandToRun>(input.clone()).unwrap_err();
            assert!(error.to_string().contains("unknown field `firecracker_vm`"));
        }
    }
}

#[test]
fn agent_specs_reject_retired_vm_fields_regardless_of_permissions() {
    use crate::agent::AgentSpawnSpec;
    for permission in [serde_json::Value::Null, serde_json::json!("skip")] {
        let mut input = serde_json::json!({"kind":"codex", "permission_mode":permission});
        assert!(serde_json::from_value::<AgentSpawnSpec>(input.clone()).is_ok());
        for value in [serde_json::Value::Null, serde_json::json!({})] {
            input["firecracker"] = value;
            let error = serde_json::from_value::<AgentSpawnSpec>(input.clone()).unwrap_err();
            assert!(error.to_string().contains("unknown field `firecracker`"));
        }
    }
}

#[test]
fn live_agent_order_uses_state_recency_names_pane_and_session() {
    use crate::{agent::LiveAgentOrder, pane_id::PaneId};
    let key = |state, stamp, project, branch, pane, session| {
        LiveAgentOrder::new(
            state,
            stamp,
            project,
            branch,
            PaneId::from_legacy(pane, false),
            session,
        )
    };
    let ordered = [
        key(Some(AgentState::Waiting), None, None, None, 9, "z"),
        key(Some(AgentState::Busy), Some(20), None, None, 9, "z"),
        key(
            Some(AgentState::Busy),
            Some(10),
            Some("a"),
            Some("a"),
            1,
            "a",
        ),
        key(
            Some(AgentState::Busy),
            Some(10),
            Some("a"),
            Some("a"),
            1,
            "b",
        ),
        key(
            Some(AgentState::Busy),
            Some(10),
            Some("a"),
            Some("a"),
            2,
            "a",
        ),
        key(
            Some(AgentState::Busy),
            Some(10),
            Some("a"),
            Some("b"),
            1,
            "a",
        ),
        key(Some(AgentState::Busy), Some(10), Some("a"), None, 1, "a"),
        key(Some(AgentState::Busy), Some(10), Some("b"), None, 1, "a"),
        key(Some(AgentState::Busy), Some(10), None, None, 1, "a"),
        key(Some(AgentState::Busy), None, Some("a"), Some("a"), 1, "a"),
        key(
            Some(AgentState::Idle),
            Some(30),
            Some("a"),
            Some("a"),
            1,
            "a",
        ),
    ];
    assert!(ordered.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn pane_hook_recency_is_optional_and_roundtrips() {
    use crate::data::PaneInfo;
    let mut value = serde_json::to_value(PaneInfo::default()).unwrap();
    assert!(value.get("last_hook_at_ms").is_none());
    assert_eq!(
        serde_json::from_value::<PaneInfo>(value.clone())
            .unwrap()
            .process
            .last_hook_at_ms,
        None
    );
    value["last_hook_at_ms"] = serde_json::json!(123);
    let pane: PaneInfo = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(pane.process.last_hook_at_ms, Some(123));
    assert_eq!(serde_json::to_value(pane).unwrap(), value);
}

/// `PaneInfo` fixtures for the byte-identical wire goldens below.
///
/// The golden strings were produced by the serializer at facd23623, before `PaneInfo` grouped
/// its fields, and pasted in verbatim. Only the construction code here may follow the Rust
/// layout; a golden string must never be regenerated to match a new serializer.
mod pane_info_fixtures {
    use crate::agent::AgentInfo;
    use crate::command::PaneTarget;
    use crate::data::PaneInfo;
    use crate::internal_ids::ClientId;
    use crate::multipane::{MultipaneDirection, MultipaneId, MultipaneInfo, MultipaneSplit};
    use crate::pane_id::PaneId;
    use crate::pane_tabs::{PaneTabsId, PaneTabsInfo};
    use crate::position::{CellCoordinates, Column, ColumnCount, Row, RowCount};
    use crate::program_status::{ProgramState, ProgramStatusRecord, ProgramStatusView};

    fn rects(pane: &mut PaneInfo, outer: [usize; 4], content: [usize; 4]) {
        pane.geometry.outer.x = Column::new(outer[0]);
        pane.geometry.outer.y = Row::new(outer[1]);
        pane.geometry.outer.columns = ColumnCount::new(outer[2]);
        pane.geometry.outer.rows = RowCount::new(outer[3]);
        pane.geometry.content.x = Column::new(content[0]);
        pane.geometry.content.y = Row::new(content[1]);
        pane.geometry.content.columns = ColumnCount::new(content[2]);
        pane.geometry.content.rows = RowCount::new(content[3]);
    }

    /// A focused, framed terminal pane running a shell.
    pub fn terminal() -> PaneInfo {
        let mut pane = PaneInfo {
            id: PaneId::from_legacy(3, false),
            ..Default::default()
        };
        pane.focus.is_focused = true;
        pane.focus.is_selectable = true;
        pane.title = "zsh".to_owned();
        rects(&mut pane, [0, 0, 80, 24], [1, 1, 78, 22]);
        pane.geometry.cursor = Some(CellCoordinates::new(Column::new(4), Row::new(2)));
        pane.process.cwd = Some("/home/me/work".to_owned());
        pane
    }

    /// An unselectable, borderless plugin pane.
    pub fn plugin() -> PaneInfo {
        let mut pane = PaneInfo {
            id: PaneId::from_legacy(7, true),
            ..Default::default()
        };
        pane.title = "compact-bar".to_owned();
        rects(&mut pane, [0, 24, 80, 1], [0, 24, 80, 1]);
        pane.process.plugin_url = Some("yinz:compact-bar".to_owned());
        pane
    }

    /// Every optional field absent: the defaults plus an id.
    pub fn absent() -> PaneInfo {
        PaneInfo {
            id: PaneId::from_legacy(1, false),
            ..Default::default()
        }
    }

    /// Every optional field set, with awkward values where serde has edge cases.
    pub fn all_set() -> PaneInfo {
        let mut pane = PaneInfo {
            id: PaneId::from_legacy(u32::MAX, false),
            ..Default::default()
        };
        pane.metadata
            .insert("note".to_owned(), serde_json::json!({"k": [1, "two"]}));
        pane.metadata.insert("n".to_owned(), serde_json::json!(-3));
        pane.pane_tabs = Some(PaneTabsInfo {
            overlay_group: true,
            id: PaneTabsId(9),
            pane_id: PaneId::from_legacy(u32::MAX, false),
            tabs: Vec::new(),
            active: 0,
            bar_focused: vec![ClientId::new(2)],
        });
        pane.multipane = Some(MultipaneInfo {
            id: MultipaneId(4),
            children: [PaneId::from_legacy(5, false), PaneId::from_legacy(6, true)],
            x: 1,
            y: 2,
            rows: 3,
            columns: 4,
            split: MultipaneSplit {
                direction: MultipaneDirection::TopBottom,
                ratio: 2500,
            },
        });
        pane.focus.is_focused = true;
        pane.focus.is_fullscreen = true;
        pane.focus.is_floating = true;
        pane.focus.is_suppressed = true;
        pane.focus.is_stack_list_member = true;
        pane.title = "claude \"q\"".to_owned();
        pane.display_title = Some("Claude – ünïcode".to_owned());
        pane.process.exited = true;
        pane.process.exit_status = Some(-9);
        pane.process.is_held = true;
        pane.process.restart_error = Some("no restart".to_owned());
        pane.process.last_agent_session_id = Some("session-1".to_owned());
        rects(&mut pane, [10, 5, 60, 20], [11, 6, 58, 18]);
        pane.geometry.cursor = Some(CellCoordinates::new(Column::new(57), Row::new(17)));
        pane.process.terminal_command = Some("claude --resume".to_owned());
        pane.process.plugin_url = Some("file:/tmp/p.scm".to_owned());
        pane.focus.is_selectable = true;
        pane.index_in_pane_group.insert(ClientId::new(1), 0);
        pane.index_in_pane_group.insert(ClientId::new(3), 2);
        pane.default_fg = Some("#00e000".to_owned());
        pane.default_bg = Some("#001a3a".to_owned());
        pane.process.cwd = Some("/srv/x".to_owned());
        pane.process.host = Some("build-box".to_owned());
        pane.process.target = PaneTarget::Ssh {
            host: "me@build-box".to_owned(),
        };
        let mut agent: AgentInfo =
            serde_json::from_str(r#"{"kind":"claude","state":"Waiting"}"#).unwrap();
        agent.detail = Some("Bash".to_owned());
        agent.session_id = Some("session-1".to_owned());
        pane.process.agent = Some(agent);
        let record = ProgramStatusRecord {
            id: Some("job".to_owned()),
            state: Some(ProgramState::Blocked),
            progress: Some(40),
            updated_ms: u64::MAX,
            ..Default::default()
        };
        pane.process.program_status = ProgramStatusView {
            records: vec![record.clone()],
            current: Some(record),
        };
        pane.process.last_hook_at_ms = Some(-1);
        pane
    }

    /// A floating pane whose outer and content rectangles differ on every axis.
    pub fn outer_differs_from_content() -> PaneInfo {
        let mut pane = PaneInfo {
            id: PaneId::from_legacy(12, false),
            ..Default::default()
        };
        pane.focus.is_floating = true;
        pane.focus.is_selectable = true;
        pane.title = "floating".to_owned();
        rects(&mut pane, [20, 8, 40, 12], [21, 9, 38, 10]);
        pane
    }
}

/// Wire strings serialized at facd23623, before `PaneInfo` grouped its fields. Never regenerate
/// them: they are the compatibility contract, compared as exact strings because
/// `serde_json::Value` equality ignores key order even with `preserve_order`.
#[rustfmt::skip]
mod pane_info_goldens {
    pub const TERMINAL: &str = r##"{"metadata":{},"id":3,"is_plugin":false,"is_focused":true,"is_fullscreen":false,"is_floating":false,"is_suppressed":false,"is_stack_list_member":false,"title":"zsh","exited":false,"exit_status":null,"is_held":false,"restart_error":null,"pane_x":0,"pane_content_x":1,"pane_y":0,"pane_content_y":1,"pane_rows":24,"pane_content_rows":22,"pane_columns":80,"pane_content_columns":78,"cursor_coordinates_in_pane":[4,2],"terminal_command":null,"plugin_url":null,"is_selectable":true,"index_in_pane_group":{},"default_fg":null,"default_bg":null,"cwd":"/home/me/work","host":null,"target":"Local","agent":null}"##;
    pub const PLUGIN: &str = r##"{"metadata":{},"id":7,"is_plugin":true,"is_focused":false,"is_fullscreen":false,"is_floating":false,"is_suppressed":false,"is_stack_list_member":false,"title":"compact-bar","exited":false,"exit_status":null,"is_held":false,"restart_error":null,"pane_x":0,"pane_content_x":0,"pane_y":24,"pane_content_y":24,"pane_rows":1,"pane_content_rows":1,"pane_columns":80,"pane_content_columns":80,"cursor_coordinates_in_pane":null,"terminal_command":null,"plugin_url":"yinz:compact-bar","is_selectable":false,"index_in_pane_group":{},"default_fg":null,"default_bg":null,"cwd":null,"host":null,"target":"Local","agent":null}"##;
    pub const ABSENT: &str = r##"{"metadata":{},"id":1,"is_plugin":false,"is_focused":false,"is_fullscreen":false,"is_floating":false,"is_suppressed":false,"is_stack_list_member":false,"title":"","exited":false,"exit_status":null,"is_held":false,"restart_error":null,"pane_x":0,"pane_content_x":0,"pane_y":0,"pane_content_y":0,"pane_rows":0,"pane_content_rows":0,"pane_columns":0,"pane_content_columns":0,"cursor_coordinates_in_pane":null,"terminal_command":null,"plugin_url":null,"is_selectable":false,"index_in_pane_group":{},"default_fg":null,"default_bg":null,"cwd":null,"host":null,"target":"Local","agent":null}"##;
    pub const ALL_SET: &str = r##"{"metadata":{"n":-3,"note":{"k":[1,"two"]}},"pane_tabs":{"overlay_group":true,"id":9,"pane_id":{"Terminal":4294967295},"tabs":[],"active":0,"bar_focused":[2]},"multipane":{"id":4,"children":[{"Terminal":5},{"Plugin":6}],"x":1,"y":2,"rows":3,"columns":4,"split":{"direction":"TopBottom","ratio":2500}},"id":4294967295,"is_plugin":false,"is_focused":true,"is_fullscreen":true,"is_floating":true,"is_suppressed":true,"is_stack_list_member":true,"title":"claude \"q\"","display_title":"Claude – ünïcode","exited":true,"exit_status":-9,"is_held":true,"restart_error":"no restart","last_agent_session_id":"session-1","pane_x":10,"pane_content_x":11,"pane_y":5,"pane_content_y":6,"pane_rows":20,"pane_content_rows":18,"pane_columns":60,"pane_content_columns":58,"cursor_coordinates_in_pane":[57,17],"terminal_command":"claude --resume","plugin_url":"file:/tmp/p.scm","is_selectable":true,"index_in_pane_group":{"1":0,"3":2},"default_fg":"#00e000","default_bg":"#001a3a","cwd":"/srv/x","host":"build-box","target":{"Ssh":{"host":"me@build-box"}},"agent":{"kind":"claude","state":"Waiting","source":"Spawned","detail":"Bash","waiting_on":null,"wait_needs_a_person":false,"cwd":null,"session_id":"session-1","run_id":null},"program_status":{"records":[{"id":"job","state":"Blocked","kind":null,"progress":40,"app":null,"title":null,"msg":null,"updated_ms":18446744073709551615}],"current":{"id":"job","state":"Blocked","kind":null,"progress":40,"app":null,"title":null,"msg":null,"updated_ms":18446744073709551615}},"last_hook_at_ms":-1}"##;
    pub const OUTER_DIFFERS_FROM_CONTENT: &str = r##"{"metadata":{},"id":12,"is_plugin":false,"is_focused":false,"is_fullscreen":false,"is_floating":true,"is_suppressed":false,"is_stack_list_member":false,"title":"floating","exited":false,"exit_status":null,"is_held":false,"restart_error":null,"pane_x":20,"pane_content_x":21,"pane_y":8,"pane_content_y":9,"pane_rows":12,"pane_content_rows":10,"pane_columns":40,"pane_content_columns":38,"cursor_coordinates_in_pane":null,"terminal_command":null,"plugin_url":null,"is_selectable":true,"index_in_pane_group":{},"default_fg":null,"default_bg":null,"cwd":null,"host":null,"target":"Local","agent":null}"##;
    /// `yinz action list-panes --json` output for one entry wrapping [`super::pane_info_fixtures::all_set`].
    pub const LIST_PANES_ALL_SET: &str = r##"[
  {
    "metadata": {
      "n": -3,
      "note": {
        "k": [
          1,
          "two"
        ]
      }
    },
    "pane_tabs": {
      "overlay_group": true,
      "id": 9,
      "pane_id": {
        "Terminal": 4294967295
      },
      "tabs": [],
      "active": 0,
      "bar_focused": [
        2
      ]
    },
    "multipane": {
      "id": 4,
      "children": [
        {
          "Terminal": 5
        },
        {
          "Plugin": 6
        }
      ],
      "x": 1,
      "y": 2,
      "rows": 3,
      "columns": 4,
      "split": {
        "direction": "TopBottom",
        "ratio": 2500
      }
    },
    "id": 4294967295,
    "is_plugin": false,
    "is_focused": true,
    "is_fullscreen": true,
    "is_floating": true,
    "is_suppressed": true,
    "is_stack_list_member": true,
    "title": "claude \"q\"",
    "display_title": "Claude – ünïcode",
    "exited": true,
    "exit_status": -9,
    "is_held": true,
    "restart_error": "no restart",
    "last_agent_session_id": "session-1",
    "pane_x": 10,
    "pane_content_x": 11,
    "pane_y": 5,
    "pane_content_y": 6,
    "pane_rows": 20,
    "pane_content_rows": 18,
    "pane_columns": 60,
    "pane_content_columns": 58,
    "cursor_coordinates_in_pane": [
      57,
      17
    ],
    "terminal_command": "claude --resume",
    "plugin_url": "file:/tmp/p.scm",
    "is_selectable": true,
    "index_in_pane_group": {
      "1": 0,
      "3": 2
    },
    "default_fg": "#00e000",
    "default_bg": "#001a3a",
    "cwd": "/srv/x",
    "host": "build-box",
    "target": {
      "Ssh": {
        "host": "me@build-box"
      }
    },
    "agent": {
      "kind": "claude",
      "state": "Waiting",
      "source": "Spawned",
      "detail": "Bash",
      "waiting_on": null,
      "wait_needs_a_person": false,
      "cwd": null,
      "session_id": "session-1",
      "run_id": null
    },
    "program_status": {
      "records": [
        {
          "id": "job",
          "state": "Blocked",
          "kind": null,
          "progress": 40,
          "app": null,
          "title": null,
          "msg": null,
          "updated_ms": 18446744073709551615
        }
      ],
      "current": {
        "id": "job",
        "state": "Blocked",
        "kind": null,
        "progress": 40,
        "app": null,
        "title": null,
        "msg": null,
        "updated_ms": 18446744073709551615
      }
    },
    "last_hook_at_ms": -1,
    "tab_id": 2,
    "tab_position": 1,
    "tab_name": "agents",
    "pane_command": "claude --resume",
    "pane_cwd": "/srv/x"
  }
]"##;
}

#[test]
fn pane_info_json_is_byte_identical_to_main() {
    use crate::data::PaneInfo;
    use pane_info_fixtures::*;
    use pane_info_goldens::*;
    for (name, pane, golden) in [
        ("terminal", terminal(), TERMINAL),
        ("plugin", plugin(), PLUGIN),
        ("absent", absent(), ABSENT),
        ("all set", all_set(), ALL_SET),
        (
            "outer differs from content",
            outer_differs_from_content(),
            OUTER_DIFFERS_FROM_CONTENT,
        ),
    ] {
        assert_eq!(serde_json::to_string(&pane).unwrap(), golden, "{name}");
        assert_eq!(
            serde_json::from_str::<PaneInfo>(golden).unwrap(),
            pane,
            "{name}"
        );
    }
}

#[test]
fn list_panes_json_is_byte_identical_to_main() {
    use crate::data::PaneListEntry;
    use crate::internal_ids::{TabId, TabPosition};
    let mut entry = PaneListEntry {
        pane_info: pane_info_fixtures::all_set(),
        tab_id: TabId::new(2),
        tab_position: TabPosition::new(1),
        tab_name: "agents".to_owned(),
        tab_incarnation: None,
        pane_command: Some("claude --resume".to_owned()),
        pane_cwd: Some("/srv/x".to_owned()),
    };
    // The exact `list-panes --json` path: a pretty-printed slice of entries.
    assert_eq!(
        serde_json::to_string_pretty(std::slice::from_ref(&entry)).unwrap(),
        pane_info_goldens::LIST_PANES_ALL_SET
    );
    // `PaneListEntry` flattens `PaneInfo`, and serde cannot read integer map keys back through
    // `flatten`, so a non-empty pane group does not round-trip today. That predates this
    // contract; read the golden back with the group emptied.
    let grouped = "\"index_in_pane_group\": {\n      \"1\": 0,\n      \"3\": 2\n    }";
    assert!(pane_info_goldens::LIST_PANES_ALL_SET.contains(grouped));
    let ungrouped =
        pane_info_goldens::LIST_PANES_ALL_SET.replace(grouped, "\"index_in_pane_group\": {}");
    entry.pane_info.index_in_pane_group.clear();
    assert_eq!(
        serde_json::from_str::<Vec<PaneListEntry>>(&ungrouped).unwrap(),
        vec![entry.clone()]
    );

    entry.tab_incarnation = Some("lifetime".to_owned());
    let mut current = serde_json::to_value(&entry).unwrap();
    assert_eq!(
        serde_json::from_value::<PaneListEntry>(current.clone()).unwrap(),
        entry
    );
    // An older server's entry has everything but the incarnation.
    let incarnation = current.as_object_mut().unwrap().remove("tab_incarnation");
    assert_eq!(incarnation, Some("lifetime".into()));
    entry.tab_incarnation = None;
    assert_eq!(serde_json::to_value(&entry).unwrap(), current);
}

#[test]
fn tab_incarnations_are_additive() {
    use crate::data::{ConnectToSession, TabInfo};
    let tab = TabInfo {
        incarnation: Some("lifetime".to_owned()),
        ..Default::default()
    };
    let mut wire = serde_json::to_value(&tab).unwrap();
    assert_eq!(
        serde_json::from_value::<TabInfo>(wire.clone()).unwrap(),
        tab
    );
    wire.as_object_mut().unwrap().remove("incarnation").unwrap();
    assert_eq!(serde_json::to_value(TabInfo::default()).unwrap(), wire);
    assert_eq!(
        serde_json::from_value::<TabInfo>(wire).unwrap(),
        TabInfo::default()
    );

    let switch = ConnectToSession {
        tab_incarnation: Some("lifetime".to_owned()),
        ..Default::default()
    };
    let mut wire = serde_json::to_value(&switch).unwrap();
    assert_eq!(
        serde_json::from_value::<ConnectToSession>(wire.clone()).unwrap(),
        switch
    );
    wire.as_object_mut()
        .unwrap()
        .remove("tab_incarnation")
        .unwrap();
    assert_eq!(
        serde_json::to_value(ConnectToSession::default()).unwrap(),
        wire
    );
}

#[test]
fn pane_info_without_defaulted_keys_reads_todays_defaults() {
    use crate::command::PaneTarget;
    use crate::data::PaneInfo;
    use crate::pane_id::PaneId;
    use crate::position::{Column, ColumnCount, Row, RowCount};
    // Only the keys today's `PaneInfo` requires, all with non-default values.
    let json = r#"{"id":5,"is_plugin":true,"is_focused":true,"is_fullscreen":true,"is_floating":true,"is_suppressed":true,"title":"t","exited":true,"is_held":true,"pane_x":1,"pane_content_x":2,"pane_y":3,"pane_content_y":4,"pane_rows":5,"pane_content_rows":6,"pane_columns":7,"pane_content_columns":8,"is_selectable":true,"index_in_pane_group":{"1":0}}"#;
    let pane: PaneInfo = serde_json::from_str(json).unwrap();

    let mut expected = PaneInfo {
        id: PaneId::from_legacy(5, true),
        ..Default::default()
    };
    expected.focus.is_focused = true;
    expected.focus.is_fullscreen = true;
    expected.focus.is_floating = true;
    expected.focus.is_suppressed = true;
    expected.title = "t".to_owned();
    expected.process.exited = true;
    expected.process.is_held = true;
    expected.geometry.outer.x = Column::new(1);
    expected.geometry.content.x = Column::new(2);
    expected.geometry.outer.y = Row::new(3);
    expected.geometry.content.y = Row::new(4);
    expected.geometry.outer.rows = RowCount::new(5);
    expected.geometry.content.rows = RowCount::new(6);
    expected.geometry.outer.columns = ColumnCount::new(7);
    expected.geometry.content.columns = ColumnCount::new(8);
    expected.focus.is_selectable = true;
    expected
        .index_in_pane_group
        .insert(crate::internal_ids::ClientId::new(1), 0);
    assert_eq!(pane, expected);

    // Keys with `#[serde(default)]`.
    assert!(pane.metadata.is_empty());
    assert_eq!(pane.pane_tabs, None);
    assert_eq!(pane.multipane, None);
    assert!(!pane.focus.is_stack_list_member);
    assert_eq!(pane.display_title, None);
    assert_eq!(pane.process.restart_error, None);
    assert_eq!(pane.process.last_agent_session_id, None);
    assert_eq!(pane.process.cwd, None);
    assert_eq!(pane.process.host, None);
    assert_eq!(pane.process.target, PaneTarget::Local);
    assert_eq!(pane.process.agent, None);
    assert!(pane.process.program_status.is_empty());
    assert_eq!(pane.process.last_hook_at_ms, None);
    // `Option` keys without `#[serde(default)]` are accepted when missing, too.
    assert_eq!(pane.process.exit_status, None);
    assert_eq!(pane.geometry.cursor, None);
    assert_eq!(pane.process.terminal_command, None);
    assert_eq!(pane.process.plugin_url, None);
    assert_eq!(pane.default_fg, None);
    assert_eq!(pane.default_bg, None);
}

#[test]
fn process_serial_is_optional_and_unsigned() {
    use crate::data::PaneInfo;
    let mut v = serde_json::to_value(PaneInfo::default()).unwrap();
    assert!(v.get("process_serial").is_none());
    for value in [
        serde_json::json!(null),
        serde_json::json!(1),
        serde_json::json!(u64::MAX),
    ] {
        v["process_serial"] = value.clone();
        let pane: PaneInfo = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(pane.process.process_serial, value.as_u64());
        assert_eq!(serde_json::to_value(pane).unwrap()["process_serial"], value);
    }
    for bad in [
        serde_json::json!(-1),
        serde_json::json!(1.5),
        serde_json::json!("2"),
    ] {
        v["process_serial"] = bad;
        assert!(serde_json::from_value::<PaneInfo>(v.clone()).is_err());
    }
}
