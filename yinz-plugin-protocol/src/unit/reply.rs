use crate::{decode_reply, encode_reply, SuccessReply};
use serde_json::{json, Value};
use yinz_types::plugin_data::{AttrDef, AttrKind, EntityDef};
use yinz_types::{
    data::{CommandType, PaneGitProbe},
    plugin_data::{DataEntityInfo, DataRows, DataValue, DataWatchHandle},
};

#[test]
fn typed_rows_and_catalog_keep_blob_payloads_compact_and_metadata_exact() {
    let original = DataRows {
        columns: vec!["contents".into(), "literal".into()],
        rows: vec![vec![
            DataValue::Blob(vec![0, 128, 255]),
            DataValue::Text(r#"{"$yinz-bytes":"AA=="}"#.into()),
        ]],
        truncated: true,
        next_cursor: Some(yinz_types::internal_ids::DataRowId::new(7)),
    };
    let encoded = encode_reply(
        &CommandType::DataFetch,
        SuccessReply::DataFetch(original.clone()),
    )
    .unwrap();
    assert!(encoded["rows"][0][0]["Blob"].is_object());
    assert_eq!(
        serde_json::from_value::<DataRows>(encoded).unwrap(),
        original
    );
    let catalog_original = vec![DataEntityInfo {
        namespace: "private".into(),
        owner_plugin: "file:plugin.scm".into(),
        def: EntityDef::new("files", 1)
            .attr(AttrDef::new("contents", AttrKind::Blob).default(DataValue::Blob(vec![0, 255]))),
    }];
    let encoded = encode_reply(
        &CommandType::DataCatalog,
        SuccessReply::DataCatalog(catalog_original.clone()),
    )
    .unwrap();
    assert!(encoded[0]["def"]["attrs"][0]["default"]["Blob"].is_object());
    assert_eq!(
        serde_json::from_value::<Vec<DataEntityInfo>>(encoded).unwrap(),
        catalog_original
    );
}

use base64::{engine::general_purpose::STANDARD, Engine};
use yinz_types::{
    compact_bytes::{MARKER, MAX_BYTES},
    internal_ids::{DataRowId, DataWatchId},
};

const KINDS: [CommandType; 5] = [
    CommandType::FsRead,
    CommandType::DataFetch,
    CommandType::DataWatch,
    CommandType::DataCatalog,
    CommandType::GetPaneGitProbe,
];

pub(super) fn rows(first: Vec<u8>, second: Vec<u8>) -> DataRows {
    DataRows {
        columns: vec!["left".into(), "right".into()],
        rows: vec![
            vec![DataValue::Blob(first), DataValue::Int(9)],
            vec![
                DataValue::Text("{\"$yinz-bytes\":\"%%%\"}".into()),
                DataValue::Blob(second),
            ],
        ],
        truncated: true,
        next_cursor: Some(DataRowId::new(10)),
    }
}

pub(super) fn catalog(first: Vec<u8>, second: Vec<u8>) -> Vec<DataEntityInfo> {
    vec![
        DataEntityInfo {
            namespace: "plugin:file:///own.scm".into(),
            owner_plugin: "file:///own.scm".into(),
            def: EntityDef::new("first", 2)
                .attr(AttrDef::text("label").default("preserve"))
                .attr(AttrDef::new("body", AttrKind::Blob).default(DataValue::Blob(first))),
        },
        DataEntityInfo {
            namespace: "shared:fixture".into(),
            owner_plugin: "file:///shared.scm".into(),
            def: EntityDef::new("second", 4)
                .attr(AttrDef::new("body", AttrKind::Blob).default(DataValue::Blob(second)))
                .attr(AttrDef::text("empty")),
        },
    ]
}

pub(super) fn watch(rows: DataRows) -> DataWatchHandle {
    DataWatchHandle {
        rows,
        watch_id: DataWatchId::new(12),
    }
}

pub(super) fn probe(metadata: Vec<u8>, config: Vec<u8>) -> PaneGitProbe {
    PaneGitProbe {
        metadata,
        config,
        host: "remote".into(),
        cwd: "/src".into(),
        exit_code: Some(128),
    }
}

fn marker(byte: u8, count: usize) -> Value {
    json!({MARKER: STANDARD.encode(vec![byte; count])})
}

fn populated(index: usize, first: Vec<u8>, second: Vec<u8>) -> SuccessReply {
    match index {
        0 => SuccessReply::FsRead(first),
        1 => SuccessReply::DataFetch(rows(first, second)),
        2 => SuccessReply::DataWatch(watch(rows(first, second))),
        3 => SuccessReply::DataCatalog(catalog(first, second)),
        4 => SuccessReply::GetPaneGitProbe(Some(probe(first, second))),
        _ => panic!("unknown reply fixture"),
    }
}

fn legacy_wire(reply: &SuccessReply) -> Value {
    match reply {
        SuccessReply::FsRead(bytes) => json!(bytes),
        SuccessReply::DataFetch(rows) => json!(rows),
        SuccessReply::DataWatch(handle) => json!(handle),
        SuccessReply::DataCatalog(entities) => json!(entities),
        SuccessReply::GetPaneGitProbe(probe) => json!(probe),
        SuccessReply::Json(value) => value.clone(),
    }
}

const PATHS: [&[&str]; 5] = [
    &[""],
    &["/rows/0/0/Blob", "/rows/1/1/Blob"],
    &["/rows/rows/0/0/Blob", "/rows/rows/1/1/Blob"],
    &["/0/def/attrs/1/default/Blob", "/1/def/attrs/0/default/Blob"],
    &["/metadata", "/config"],
];

#[test]
fn writer_checks_payload_kind_independently() {
    for (index, expected_kind) in KINDS.iter().enumerate() {
        for actual_kind in &KINDS {
            let reply = populated(index, vec![0, 128, 255], vec![254, 2]);
            let result = encode_reply(actual_kind, reply);
            if actual_kind == expected_kind {
                assert!(result.is_ok(), "{actual_kind}");
            } else {
                let error = format!("{:#}", result.unwrap_err());
                assert!(
                    error.contains(&format!(
                        "kind {actual_kind} does not accept {expected_kind} payload"
                    )),
                    "{error}"
                );
            }
        }
    }
}

#[test]
fn empty_array_decodes_by_selected_reply_kind() {
    let empty = json!([]);
    assert_eq!(
        decode_reply(&CommandType::FsRead, empty.clone()).unwrap(),
        SuccessReply::FsRead(vec![])
    );
    assert_eq!(
        decode_reply(&CommandType::DataCatalog, empty).unwrap(),
        SuccessReply::DataCatalog(vec![])
    );
}

#[test]
fn ordinary_json_is_opaque_and_typed_kinds_validate_the_selected_shape() {
    use CommandType::*;
    let literal = json!({"$yinz-bytes":"AID/"});
    assert_eq!(
        format!(
            "{:#}",
            encode_reply(&FsRead, SuccessReply::Json(literal.clone())).unwrap_err()
        ),
        "encoding FsRead success reply: reply kind FsRead does not accept Json payload"
    );
    assert_eq!(
        decode_reply(&FsRead, literal.clone()).unwrap(),
        SuccessReply::FsRead(vec![0, 128, 255])
    );
    assert!(decode_reply(&DataWatch, literal.clone()).is_err());
    for value in [
        literal.clone(),
        json!([literal, {"$yinz-bytes": false}, null, [0, 128, 255]]),
        Value::Null,
    ] {
        let wire = encode_reply(&GetPluginIds, SuccessReply::Json(value.clone())).unwrap();
        assert_eq!(wire, value);
        assert_eq!(
            decode_reply(&GetPluginIds, value.clone()).unwrap(),
            SuccessReply::Json(value.clone())
        );
        assert_eq!(
            decode_reply(&GetPluginIds, wire).unwrap(),
            SuccessReply::Json(value)
        );
    }
    assert!(encode_reply(&GetPluginIds, SuccessReply::FsRead(vec![])).is_err());
    assert_eq!(
        encode_reply(&GetPaneGitProbe, SuccessReply::GetPaneGitProbe(None)).unwrap(),
        Value::Null
    );
    assert_eq!(
        decode_reply(&GetPaneGitProbe, Value::Null).unwrap(),
        SuccessReply::GetPaneGitProbe(None)
    );
    for kind in &KINDS[..4] {
        assert!(decode_reply(kind, Value::Null).is_err(), "{kind}");
    }
}

#[test]
fn data_fetch_rejects_numeric_object_key_in_rows() {
    let mut wire = json!({"columns":["blob"],"rows":{"01":[{"Blob":{"$yinz-bytes":"AID/"}}]},
        "truncated":false,"next_cursor":null});
    let error = format!(
        "{:#}",
        decode_reply(&CommandType::DataFetch, wire.clone()).unwrap_err()
    );
    assert!(error.contains("expected a sequence"), "{error}");
    wire["rows"] = json!([wire["rows"]["01"].take()]);
    assert_eq!(
        decode_reply(&CommandType::DataFetch, wire).unwrap(),
        SuccessReply::DataFetch(DataRows {
            columns: vec!["blob".into()],
            rows: vec![vec![DataValue::Blob(vec![0, 128, 255])]],
            ..Default::default()
        })
    );
}

#[test]
fn replies_preserve_metadata_and_validate_each_binary_slot() {
    for (index, kind) in KINDS.iter().enumerate() {
        for (first, second) in [(vec![], vec![]), (vec![0, 128, 255], vec![254, 2])] {
            let reply = populated(index, first.clone(), second.clone());
            let legacy = legacy_wire(&reply);
            let mut expected = legacy.clone();
            for (path, bytes) in PATHS[index].iter().zip([first, second]) {
                *expected.pointer_mut(path).unwrap() = json!({MARKER: STANDARD.encode(bytes)});
            }
            assert_eq!(encode_reply(kind, reply).unwrap(), expected);
            assert_eq!(
                decode_reply(kind, expected).unwrap(),
                decode_reply(kind, legacy).unwrap()
            );
        }
        for path in PATHS[index] {
            let mut wire = legacy_wire(&populated(index, vec![], vec![]));
            for invalid in [
                json!([256]),
                json!([null]),
                json!({MARKER:"%%%"}),
                json!({MARKER:"AA==","extra":0}),
            ] {
                *wire.pointer_mut(path).unwrap() = invalid;
                assert!(
                    decode_reply(kind, wire.clone()).is_err(),
                    "{kind} at {path}"
                );
            }
        }
    }
}

fn positional_rows(rows: &mut Value) -> Value {
    json!([
        rows["columns"].take(),
        rows["rows"].take(),
        rows["truncated"].take(),
        rows["next_cursor"].take()
    ])
}

#[test]
fn positional_replies_and_legacy_aggregate_budgets() {
    use crate::reply::decode_with_limit;
    for (index, kind) in KINDS.iter().enumerate() {
        for extra in [0, 1] {
            let n = 3 + extra;
            let (first, second) = match kind {
                CommandType::FsRead => (vec![255; n], vec![]),
                CommandType::GetPaneGitProbe => (vec![128; 3], vec![255; n]),
                _ => (vec![128], vec![255; n - 1]),
            };
            let reply = populated(index, first, second);
            let named = legacy_wire(&reply);
            let mut positional = named.clone();
            match kind {
                CommandType::DataFetch => positional = positional_rows(&mut positional),
                CommandType::DataWatch => {
                    let watch_id = positional["watch_id"].take();
                    let positional_rows = positional_rows(&mut positional["rows"]);
                    let outer_only = json!([watch_id, named["rows"]]);
                    let inner_only = json!({"watch_id":watch_id, "rows":positional_rows});
                    for mixed in [outer_only, inner_only] {
                        let result = decode_with_limit(kind, mixed, 3);
                        if extra == 0 {
                            assert_eq!(result.unwrap(), reply);
                        } else {
                            assert!(result.is_err());
                        }
                    }
                    positional = json!([watch_id, positional_rows]);
                },
                CommandType::DataCatalog => {
                    let attr = &mut positional[0]["def"]["attrs"][1];
                    *attr = json!([
                        attr["name"].take(),
                        attr["kind"].take(),
                        attr["indexed"].take(),
                        attr["full_text"].take(),
                        attr["unique"].take(),
                        attr["required"].take(),
                        attr["default"].take()
                    ]);
                    let entity = &mut positional[1];
                    let def = &mut entity["def"];
                    let def = json!([
                        def["name"].take(),
                        def["version"].take(),
                        def["attrs"].take()
                    ]);
                    *entity = json!([
                        entity["namespace"].take(),
                        entity["owner_plugin"].take(),
                        def
                    ]);
                },
                CommandType::GetPaneGitProbe => {
                    positional = json!(["remote", "/src", 128, named["metadata"], named["config"]]);
                },
                _ => {},
            }
            for wire in [named, positional] {
                let result = decode_with_limit(kind, wire, 3);
                if extra == 0 {
                    assert_eq!(result.unwrap(), reply);
                } else {
                    assert!(result.is_err());
                }
            }
        }
    }
    let kind = CommandType::GetPaneGitProbe;
    let positional = json!(["remote", "/src", 128, {"$yinz-bytes":"AID/"}, [255]]);
    assert_eq!(
        decode_reply(&kind, positional).unwrap(),
        SuccessReply::GetPaneGitProbe(Some(probe(vec![0, 128, 255], vec![255])))
    );
    assert!(decode_with_limit(&kind, json!(["remote", "/src", 128, [0, 1, 2, 3], []]), 3).is_err());
}

#[test]
fn large_reply_slots_round_trip_at_the_limit() {
    for (index, kind) in KINDS.iter().enumerate() {
        for (slot, path) in PATHS[index].iter().copied().enumerate() {
            let payload = |length| {
                if slot == 0 {
                    populated(index, vec![255; length], vec![])
                } else {
                    populated(index, vec![], vec![128; length])
                }
            };
            let wire = encode_reply(kind, payload(MAX_BYTES)).unwrap();
            assert_eq!(wire.pointer(path).unwrap().as_object().unwrap().len(), 1);
            assert_eq!(decode_reply(kind, wire).unwrap(), payload(MAX_BYTES));

            assert!(encode_reply(kind, payload(MAX_BYTES + 1)).is_err());
            let mut independent = legacy_wire(&payload(0));
            *independent.pointer_mut(path).unwrap() = marker(255, MAX_BYTES + 1);
            assert!(decode_reply(kind, independent).is_err(), "{kind}/{path}");
        }
    }
}

#[test]
fn large_split_data_budget_and_independently_bounded_git_fields() {
    for (index, kind) in KINDS.iter().enumerate().skip(1) {
        for extra in [0, 1] {
            let tail = MAX_BYTES - 1 + extra;
            let result = encode_reply(kind, populated(index, vec![128], vec![255; tail]));
            let success = extra == 0 || *kind == CommandType::GetPaneGitProbe;
            if success {
                assert_eq!(
                    decode_reply(kind, result.unwrap()).unwrap(),
                    populated(index, vec![128], vec![255; tail])
                );
            } else if *kind == CommandType::DataFetch {
                assert_eq!(
                    format!("{:#}", result.unwrap_err()),
                    "encoding DataFetch success reply: binary slot RowBlob: binary payload exceeds 67108864 decoded bytes"
                );
            } else {
                assert!(result.is_err());
            }
            let mut independent = legacy_wire(&populated(index, vec![], vec![]));
            *independent.pointer_mut(PATHS[index][0]).unwrap() = marker(128, 1);
            *independent.pointer_mut(PATHS[index][1]).unwrap() = marker(255, tail);
            let result = decode_reply(kind, independent);
            if success {
                assert_eq!(
                    result.unwrap(),
                    populated(index, vec![128], vec![255; tail])
                );
            } else {
                assert!(
                    format!("{:#}", result.unwrap_err()).contains("exceeds 67108864 decoded bytes")
                );
            }
        }
    }
}

use crate::{decode_typed_reply, encode_typed_reply, reply_model, LaunchReply, TypedReply};
use std::{collections::BTreeMap, time::Duration};
use yinz_types::{
    data::{
        FileMetadata, FsEntry, LayoutMetadata, NotificationInfo, OpenPaneInNewTabResponse,
        OrphanedPane, PaneContents, PaneId, PaneInfo, PaneManifest, PaneMetadata, PluginIds,
        PluginInstanceInfo, ResolvedProject, SelectedText, SessionInfo, SessionListSnapshot,
        TabInfo, TabMetadata,
    },
    internal_ids::{AttachmentGeneration, ClientId, PluginId, TabId, TabPosition, TerminalId},
    multipane::{MultipaneDirection, MultipaneId, MultipaneInfo, MultipaneSplit},
    pane_tabs::{PaneTabDescriptor, PaneTabInfo, PaneTabLoadState, PaneTabsId, PaneTabsInfo},
    position::{Column, ColumnCount, Line, Position, Row, RowCount},
};

fn typed(command: CommandType, wire: Value, expected: TypedReply) {
    typed_with_canonical(command, wire.clone(), wire, expected);
}

fn callback_reply(command: CommandType, wire: &Value) -> anyhow::Result<TypedReply> {
    let frame = crate::v1::CODEC.encode_json(&json!({
        "HostReply": {"exchange_id":3,"next_id":4,"reply":{"Ok":wire}}
    }))?;
    crate::postcard::Codec::Json
        .decode_answer(&frame[4..], crate::postcard::ExpectedReply::Json)?
        .reply
        .unwrap()
        .typed(command)
}

fn typed_with_canonical(command: CommandType, wire: Value, canonical: Value, expected: TypedReply) {
    assert_eq!(reply_model(&command), expected.model());
    assert_eq!(
        callback_reply(command, &wire).unwrap(),
        expected,
        "{command}"
    );
    assert_eq!(
        decode_typed_reply(&command, wire).unwrap_or_else(|error| panic!("{error:#}")),
        expected,
        "{command}"
    );
    assert_eq!(
        encode_typed_reply(&command, expected).unwrap(),
        canonical,
        "{command}"
    );
}

fn invalid(command: &CommandType, wire: Value) {
    assert!(
        callback_reply(*command, &wire).is_err(),
        "{command} accepted {wire}"
    );
    assert!(
        decode_typed_reply(command, wire.clone()).is_err(),
        "{command} accepted {wire}"
    );
}

fn without(mut wire: Value, key: &str) -> Value {
    assert!(
        wire.as_object_mut().unwrap().shift_remove(key).is_some(),
        "{key}"
    );
    wire
}

#[test]
fn sdk_reply_model_selection_and_bare_values() {
    use CommandType::*;
    for command in [
        ListClients,
        RunCommandInPane,
        PublishProjectLocations,
        SetCommands,
        ReplyToCall,
        CallCommand,
        TestPlugin,
    ] {
        typed(command, Value::Null, TypedReply::Unit(()));
    }
    typed(GetPaneInfo, Value::Null, TypedReply::PaneInfo(None));
    typed(
        GetPaneRunningCommand,
        json!(["/bin/sh", "-l"]),
        TypedReply::Strings(vec!["/bin/sh".into(), "-l".into()]),
    );
    typed(
        OpenCommandPane,
        json!({"Terminal":7}),
        TypedReply::Launch(LaunchReply::NullableTerminal(Some(TerminalId::new(7)))),
    );
    assert!(encode_typed_reply(&GetPaneInfo, TypedReply::Unit(())).is_err());
    assert!(encode_typed_reply(&ListClients, TypedReply::Boolean(false)).is_err());
    assert!(encode_typed_reply(
        &SpawnAgent,
        TypedReply::Launch(LaunchReply::NullableTerminal(None))
    )
    .is_err());
    invalid(&ListClients, json!([]));
}

#[test]
fn sdk_new_tab_replies_keep_nullable_identity_keys() {
    use CommandType::*;
    for command in [
        OpenCommandPaneInNewTab,
        OpenEditorPaneInNewTab,
        OpenPluginPaneInNewTab,
    ] {
        for (tab_id, tab_wire) in [(None, Value::Null), (Some(TabId::new(9)), json!(9))] {
            for (pane_id, pane_wire) in [
                (None, Value::Null),
                (
                    Some(PaneId::Terminal(TerminalId::new(7))),
                    json!({"Terminal":7}),
                ),
                (Some(PaneId::Plugin(PluginId::new(7))), json!({"Plugin":7})),
            ] {
                let response = OpenPaneInNewTabResponse { tab_id, pane_id };
                let expected = if command == OpenCommandPaneInNewTab {
                    TypedReply::NullableNewTabPane(Some(response))
                } else {
                    TypedReply::NewTabPane(response)
                };
                typed(
                    command,
                    json!({"tab_id":tab_wire,"pane_id":pane_wire}),
                    expected,
                );
            }
        }
        if let Ok(wide_tab) = usize::try_from(4294967296_u64) {
            let response = OpenPaneInNewTabResponse {
                tab_id: Some(TabId::new(wide_tab)),
                pane_id: None,
            };
            let expected = if command == OpenCommandPaneInNewTab {
                TypedReply::NullableNewTabPane(Some(response))
            } else {
                TypedReply::NewTabPane(response)
            };
            typed(
                command,
                json!({"tab_id":4294967296_u64,"pane_id":null}),
                expected,
            );
        }
        for wire in [
            json!({"tab_id":null}),
            json!({"pane_id":null}),
            json!([null, null]),
            json!({"$yinz-bytes":"AA=="}),
            json!({"tab_id":9,"pane_id":null,"extra":1}),
            json!({"tab_id":9,"pane_id":7}),
            json!({"tab_id":"9","pane_id":null}),
        ] {
            invalid(&command, wire);
        }
        if command != OpenCommandPaneInNewTab {
            invalid(&command, Value::Null);
        }
    }
    typed(
        OpenCommandPaneInNewTab,
        Value::Null,
        TypedReply::NullableNewTabPane(None),
    );
}

pub(super) fn scrollback() -> (Value, PaneContents) {
    (
        json!({"lines_above_viewport":["older"],"lines_below_viewport":[],"viewport":["line"],
            "selected_text":{"start":{"line":-2,"column":3},"end":{"line":1,"column":8}},
            "cursor":[5,2],"last_output_ms_ago":21,"is_scrolled":true}),
        PaneContents {
            lines_above_viewport: vec!["older".into()],
            lines_below_viewport: vec![],
            viewport: vec!["line".into()],
            selected_text: Some(SelectedText {
                start: Position::new(-2, 3),
                end: Position::new(1, 8),
            }),
            cursor: Some((5, 2).into()),
            last_output_ms_ago: Some(yinz_types::units::ElapsedMillis::new(21)),
            is_scrolled: true,
        },
    )
}

#[test]
fn sdk_scrollback_keeps_named_selection_and_cursor_tuple() {
    use CommandType::GetPaneScrollback;
    let (wire, value) = scrollback();
    typed(
        GetPaneScrollback,
        wire.clone(),
        TypedReply::Scrollback(Some(value.clone())),
    );
    let mut inactive = wire.clone();
    inactive["last_output_ms_ago"] = Value::Null;
    inactive["is_scrolled"] = json!(false);
    typed(
        GetPaneScrollback,
        inactive,
        TypedReply::Scrollback(Some(PaneContents {
            last_output_ms_ago: None,
            is_scrolled: false,
            ..value
        })),
    );
    typed(GetPaneScrollback, Value::Null, TypedReply::Scrollback(None));
    for key in ["last_output_ms_ago", "is_scrolled"] {
        invalid(&GetPaneScrollback, without(wire.clone(), key));
    }
    for (path, wrong) in [
        (
            "/selected_text",
            json!([{"line":-2,"column":3},{"line":1,"column":8}]),
        ),
        ("/selected_text/start", json!([-2, 3])),
        ("/selected_text/end", json!([1, 8])),
        ("/cursor", json!({"x":5,"y":2})),
        ("/cursor", json!([5, 2, 0])),
        ("/last_output_ms_ago", json!(-1)),
    ] {
        let mut wrong_wire = wire.clone();
        *wrong_wire.pointer_mut(path).unwrap() = wrong;
        invalid(&GetPaneScrollback, wrong_wire);
    }
}

#[test]
fn sdk_ordinary_replies_validate_nested_wire_shapes() {
    use CommandType::*;
    for command in [
        ShowFloatingPanes,
        HideFloatingPanes,
        SetPaneMetadata,
        RemovePaneMetadata,
    ] {
        for changed in [false, true] {
            typed(command, json!(changed), TypedReply::Boolean(changed));
        }
        invalid(&command, Value::Null);
        invalid(&command, json!({"Err":"refused"}));
    }
    typed(SaveSession, json!(true), TypedReply::Boolean(true));
    typed(PublishProjectLocations, Value::Null, TypedReply::Unit(()));
    for command in [GetLayoutDir, GetUserPluginDir] {
        typed(command, json!(""), TypedReply::String(String::new()));
    }
    typed(GetPanePid, json!(-1), TypedReply::Signed(-1));
    typed(
        GetPaneCwd,
        json!("/work"),
        TypedReply::String("/work".into()),
    );
    invalid(&GetPanePid, Value::Null);
    invalid(&GetPaneCwd, Value::Null);
    for offset in [None, Some(-21600), Some(19800)] {
        typed(
            GetLocalUtcOffset,
            json!(offset),
            TypedReply::NullableSigned(offset),
        );
    }
    typed(
        GetClientTimezone,
        json!("America/Chicago"),
        TypedReply::NullableString(Some("America/Chicago".into())),
    );
    typed(
        GetClientTimezone,
        Value::Null,
        TypedReply::NullableString(None),
    );
    invalid(&GetLocalUtcOffset, json!("19800"));
    invalid(&GetClientTimezone, json!(19800));
    for (wire, time) in [
        (Value::Null, None),
        (json!(0), Some(0)),
        (json!(18446744073709551615_u64), Some(u64::MAX)),
    ] {
        typed(
            CurrentSessionLastSavedTime,
            wire,
            TypedReply::NullableUnsigned(time),
        );
    }
    for wire in [json!(-1), json!(1.5), json!("0")] {
        invalid(&CurrentSessionLastSavedTime, wire);
    }

    let focused = json!({"tab_id":4294967295_u64,"pane_id":{"Plugin":7}});
    typed(
        GetFocusedPaneInfo,
        focused.clone(),
        TypedReply::FocusedPaneInfo(crate::FocusedPaneInfo {
            tab_id: u32::MAX,
            pane_id: PaneId::Plugin(PluginId::new(7)),
        }),
    );
    for wire in [
        without(focused.clone(), "tab_id"),
        without(focused, "pane_id"),
        json!({"tab_id":4294967296_u64,"pane_id":{"Plugin":7}}),
        json!({"tab_id":1,"pane_id":null}),
        json!({"tab_id":1,"pane_id":{"Other":7}}),
    ] {
        invalid(&GetFocusedPaneInfo, wire);
    }

    let layout = json!({"layout":"layout {}","metadata":{
        "tabs":[{"name":null,"panes":[{"name":"clock","is_plugin":true,"is_builtin_plugin":true}]}],
        "creation_time":"1","update_time":"2"
    }});
    typed(
        DumpSessionLayout,
        layout.clone(),
        TypedReply::DumpSessionLayout(crate::DumpSessionLayout {
            layout: "layout {}".into(),
            metadata: Some(LayoutMetadata {
                tabs: vec![TabMetadata {
                    name: None,
                    panes: vec![PaneMetadata {
                        name: Some("clock".into()),
                        is_plugin: true,
                        is_builtin_plugin: true,
                    }],
                }],
                creation_time: "1".into(),
                update_time: "2".into(),
            }),
        }),
    );
    invalid(&DumpSessionLayout, without(layout, "metadata"));

    ordinary_launch_replies();
    ordinary_project_replies();
    ordinary_fs_and_data_replies();
    ordinary_notification_replies();
    ordinary_agent_provider_replies();
    check_pane_tabs_shapes(|wire, group, canonical| {
        let command = PaneTabs;
        if let Some(group) = group {
            typed_with_canonical(command, wire, canonical, TypedReply::PaneTabs(Some(group)));
        } else {
            invalid(&command, wire);
        }
    });
    typed(PaneTabs, Value::Null, TypedReply::PaneTabs(None));

    for command in [CreateMultipane, ReplaceMultipaneChild, UpdateMultipane] {
        let expected = |info| {
            if command == UpdateMultipane {
                TypedReply::Multipane(info)
            } else {
                TypedReply::NullableMultipane(Some(info))
            }
        };
        check_multipane(|wire, native, valid| {
            if valid {
                typed(command, wire, expected(native));
            } else {
                invalid(&command, wire);
                assert!(encode_typed_reply(&command, expected(native)).is_err());
            }
        });
        if command == UpdateMultipane {
            invalid(&command, Value::Null);
        } else {
            typed(command, Value::Null, TypedReply::NullableMultipane(None));
        }
    }
}

fn ordinary_launch_replies() {
    use CommandType::*;
    for command in [OpenCommandPane, OpenCommandPaneNearPlugin] {
        typed(
            command,
            json!({"Terminal":7}),
            TypedReply::Launch(LaunchReply::NullableTerminal(Some(TerminalId::new(7)))),
        );
        typed(
            command,
            Value::Null,
            TypedReply::Launch(LaunchReply::NullableTerminal(None)),
        );
        invalid(&command, json!({"Plugin":7}));
    }
    let spawn = |branch: Option<&str>, cwd: Option<&str>| {
        TypedReply::Launch(LaunchReply::SpawnAgent {
            pane_id: TerminalId::new(7),
            branch: branch.map(str::to_owned),
            cwd: cwd.map(str::to_owned),
        })
    };
    for branch in [None, Some("topic")] {
        for cwd in [None, Some("/work")] {
            typed(
                SpawnAgent,
                json!({"pane_id":{"Terminal":7},"branch":branch,"cwd":cwd}),
                spawn(branch, cwd),
            );
        }
    }
    let restart = |session_id: Option<&str>, command: &[&str]| {
        TypedReply::Launch(LaunchReply::RestartAgentPane {
            pane_id: TerminalId::new(7),
            session_id: session_id.map(str::to_owned),
            command: command.iter().map(|arg| (*arg).into()).collect(),
        })
    };
    for session_id in [None, Some("session")] {
        typed(
            RestartAgentPane,
            json!({"pane_id":{"Terminal":7},"session_id":session_id,"command":["agent","resume"]}),
            restart(session_id, &["agent", "resume"]),
        );
    }
    for (kind, base, fields) in [
        (
            SpawnAgent,
            json!({"pane_id":{"Terminal":7},"branch":null,"cwd":"/work"}),
            ["pane_id", "branch", "cwd"],
        ),
        (
            RestartAgentPane,
            json!({"pane_id":{"Terminal":7},"session_id":null,"command":["agent"]}),
            ["pane_id", "session_id", "command"],
        ),
    ] {
        invalid(&kind, Value::Null);
        for field in fields {
            invalid(&kind, without(base.clone(), field));
        }
        let mut opposite = base.clone();
        opposite["pane_id"] = json!({"Plugin":7});
        invalid(&kind, opposite);
        let mut extra = base.clone();
        extra["extra"] = Value::Null;
        invalid(&kind, extra);
        for field in &fields[1..] {
            let mut wrong = base.clone();
            wrong[*field] = json!(false);
            invalid(&kind, wrong);
        }
    }
    invalid(
        &RestartAgentPane,
        json!({"pane_id":{"Terminal":7},"session_id":null,"command":[]}),
    );
    invalid(
        &RestartAgentPane,
        json!({"pane_id":{"Terminal":7},"session_id":null,"command":[9]}),
    );
    assert!(encode_typed_reply(&RestartAgentPane, restart(None, &[])).is_err());
    assert!(encode_typed_reply(&RestartAgentPane, spawn(None, None)).is_err());
    assert!(encode_typed_reply(&SpawnAgent, restart(None, &["agent"])).is_err());
}

fn ordinary_project_replies() {
    use yinz_types::project_provider::ProjectProvider;
    use CommandType::*;
    let resolved = json!({"identity":"project:/work","name":"Work","root":"/work"});
    let project = ResolvedProject {
        identity: "project:/work".into(),
        name: "Work".into(),
        root: Some("/work".into()),
    };
    typed(
        ResolveProject,
        resolved.clone(),
        TypedReply::ResolvedProject(Some(project.clone())),
    );
    typed(
        ResolveProject,
        Value::Null,
        TypedReply::ResolvedProject(None),
    );
    for key in ["identity", "name", "root"] {
        invalid(&ResolveProject, without(resolved.clone(), key));
    }
    for (key, value) in [
        ("root", Value::Null),
        ("root", json!(1)),
        ("name", json!([])),
        ("extra", json!(false)),
    ] {
        let mut wrong = resolved.clone();
        wrong[key] = value;
        invalid(&ResolveProject, wrong);
    }
    assert!(encode_typed_reply(
        &ResolveProject,
        TypedReply::ResolvedProject(Some(ResolvedProject {
            root: None,
            ..project
        }))
    )
    .is_err());

    for command in [RegisterProjectProvider, GetProjectProviders] {
        let wire = json!({"id":"p","priority":4,"plugin_id":17,"generation":21});
        typed(
            command,
            json!([wire.clone()]),
            TypedReply::ProjectProviders(vec![ProjectProvider {
                id: "p".into(),
                priority: 4,
                plugin_id: 17,
                generation: 21,
            }]),
        );
        for key in ["plugin_id", "generation"] {
            invalid(&command, json!([wire.clone(), without(wire.clone(), key)]));
        }
    }
    for branch in [None, Some("topic")] {
        let mut wire =
            json!({"root":"/work","provider_identity":"[\"p\",\"work\"]","display_name":"Work"});
        if let Some(branch) = branch {
            wire["branch"] = json!(branch);
        }
        typed(
            ValidateProjectMatch,
            wire,
            TypedReply::ValidatedProjectMatch(crate::ValidatedProjectMatch {
                root: "/work".into(),
                provider_identity: "[\"p\",\"work\"]".into(),
                display_name: "Work".into(),
                branch: branch.map(str::to_owned),
            }),
        );
    }
}

fn ordinary_fs_and_data_replies() {
    use yinz_types::plugin_data::ApplyReport;
    use CommandType::*;
    let metadata = FileMetadata {
        is_dir: false,
        is_file: true,
        is_symlink: false,
        len: 91,
    };
    let meta = json!({"is_dir":false,"is_file":true,"is_symlink":false,"len":91});
    let one = json!({"path":"/work/file","metadata":meta.clone()});
    let two = json!({"path":"/work/link","metadata":null});
    typed(
        FsList,
        json!([one.clone(), two.clone()]),
        TypedReply::FsList(vec![
            FsEntry {
                path: "/work/file".into(),
                metadata: Some(metadata),
            },
            FsEntry {
                path: "/work/link".into(),
                metadata: None,
            },
        ]),
    );
    for wire in [
        without(two.clone(), "metadata"),
        without(two, "path"),
        json!({"path":3,"metadata":null}),
        json!({"path":"/no","metadata":false}),
        json!({"path":"/no","metadata":{"is_dir":false,"is_file":true,"is_symlink":false,"len":"91"}}),
    ] {
        invalid(&FsList, json!([one.clone(), wire]));
    }
    typed(
        FsMetadata,
        meta.clone(),
        TypedReply::FsMetadata(Some(metadata)),
    );
    typed(FsMetadata, Value::Null, TypedReply::FsMetadata(None));
    invalid(&FsMetadata, one);
    invalid(&FsMetadata, json!([meta]));
    let wire = json!({"rows_written":1,"rows_deleted":0,"ids":[8],"per_mutation":[0,1]});
    typed(
        DataApply,
        wire.clone(),
        TypedReply::DataApply(ApplyReport {
            rows_written: 1,
            rows_deleted: 0,
            ids: vec![DataRowId::new(8)],
            per_mutation: vec![0, 1],
        }),
    );
    typed(
        DataApply,
        json!({"rows_written":0,"rows_deleted":0,"ids":[],"per_mutation":[]}),
        TypedReply::DataApply(ApplyReport::default()),
    );
    invalid(&DataApply, without(wire.clone(), "per_mutation"));
    for wrong in [Value::Null, json!([false]), json!({})] {
        let mut bad = wire.clone();
        bad["per_mutation"] = wrong;
        invalid(&DataApply, bad);
    }
}

fn ordinary_notification_replies() {
    use yinz_types::{
        internal_ids::{NotificationId, SupervisorId},
        notifications::{
            NotificationData, NotificationDelivery, NotificationResolution, NotificationSource,
        },
        units::{UnixMillis, UnixSeconds},
    };
    use CommandType::*;
    let older = json!({"id":7,"message":"old","received_at_unix_ms":11});
    let old_entry = NotificationInfo {
        id: NotificationId::new(7),
        message: "old".into(),
        received_at_unix_ms: UnixMillis::new(11),
        outcome: None,
    };
    let current_empty = json!({"id":7,"message":"old","received_at_unix_ms":11,"outcome":null});
    let second_older = json!({"id":9,"message":"later","received_at_unix_ms":12});
    let second_current = json!({"id":9,"message":"later","received_at_unix_ms":12,"outcome":null});
    let second_entry = NotificationInfo {
        id: NotificationId::new(9),
        message: "later".into(),
        received_at_unix_ms: UnixMillis::new(12),
        outcome: None,
    };
    typed_with_canonical(
        ListNotifications,
        json!([older.clone(), second_older]),
        json!([current_empty.clone(), second_current.clone()]),
        TypedReply::Notifications(vec![old_entry.clone(), second_entry.clone()]),
    );
    let resolved = json!({"id":8,"message":"Done","received_at_unix_ms":12,"outcome":{
        "original":{"id":8,"received_at_unix_ms":12,"source":"Osc9","pane_id":{"Terminal":7},"plugin_id":null,
            "title":"Original","body":"body","delivery":"Both"},
        "title":"Done","body":"","delivery":"Toast","suppressed":false,"fallback_reason":null
    }});
    let entry = NotificationInfo {
        id: NotificationId::new(8),
        message: "Done".into(),
        received_at_unix_ms: UnixMillis::new(12),
        outcome: Some(NotificationResolution {
            original: NotificationData {
                id: NotificationId::new(8),
                received_at_unix_ms: UnixMillis::new(12),
                source: NotificationSource::Osc9,
                pane_id: Some(PaneId::Terminal(TerminalId::new(7))),
                plugin_id: None,
                title: "Original".into(),
                body: "body".into(),
                delivery: NotificationDelivery::Both,
            },
            title: "Done".into(),
            body: String::new(),
            delivery: NotificationDelivery::Toast,
            suppressed: false,
            fallback_reason: None,
        }),
    };
    typed_with_canonical(
        ListNotifications,
        json!([older.clone(), second_current.clone(), resolved.clone()]),
        json!([current_empty.clone(), second_current, resolved.clone()]),
        TypedReply::Notifications(vec![old_entry, second_entry, entry]),
    );
    for (key, wrong) in [
        ("id", json!("7")),
        ("message", json!(false)),
        ("received_at_unix_ms", json!("11")),
    ] {
        invalid(
            &ListNotifications,
            json!([older.clone(), without(older.clone(), key)]),
        );
        let mut wire = older.clone();
        wire[key] = wrong;
        invalid(&ListNotifications, json!([older.clone(), wire]));
    }
    for path in [
        "/outcome",
        "/outcome/suppressed",
        "/outcome/original/source",
    ] {
        let mut wrong = resolved.clone();
        *wrong.pointer_mut(path).unwrap() = json!(3);
        invalid(&ListNotifications, json!([older.clone(), wrong]));
    }
    for (path, variant) in [
        ("/outcome/delivery", "Toast"),
        ("/outcome/original/delivery", "Both"),
        ("/outcome/original/source", "Osc9"),
    ] {
        let mut wrong = resolved.clone();
        *wrong.pointer_mut(path).unwrap() = json!({variant:null});
        invalid(&ListNotifications, json!([older.clone(), wrong]));
    }
    let mut missing_resolution_key = resolved.clone();
    missing_resolution_key["outcome"] = without(resolved["outcome"].clone(), "suppressed");
    invalid(
        &ListNotifications,
        json!([older.clone(), missing_resolution_key]),
    );
    invalid(
        &ListNotifications,
        json!([older.clone(), [8, "Done", 12, null]]),
    );
    invalid(
        &ListNotifications,
        json!([older,{"id":7,"message":"old","received_at_unix_ms":11,"outcom":null}]),
    );

    let wire = json!({"host_id":"pty-7","session_name":null,"command":"agent","cwd":null,
        "child_pid":null,"started_at_unix":19,"exit_status":7,"buffered_bytes":3});
    let orphan = OrphanedPane {
        host_id: SupervisorId::new("pty-7"),
        session_name: None,
        command: "agent".into(),
        cwd: None,
        child_pid: None,
        started_at_unix: UnixSeconds::new(19),
        exit_status: Some(Some(7)),
        buffered_bytes: 3,
    };
    let mut no_code = wire.clone();
    no_code["exit_status"] = Value::Null;
    typed(
        ListOrphanedPanes,
        json!([wire.clone(), no_code.clone()]),
        TypedReply::OrphanedPanes(vec![
            orphan.clone(),
            OrphanedPane {
                exit_status: None,
                ..orphan.clone()
            },
        ]),
    );
    assert_eq!(
        encode_typed_reply(
            &ListOrphanedPanes,
            TypedReply::OrphanedPanes(vec![OrphanedPane {
                exit_status: Some(None),
                ..orphan
            }])
        )
        .unwrap(),
        json!([no_code])
    );
    invalid(
        &ListOrphanedPanes,
        json!([without(wire.clone(), "exit_status")]),
    );
    let mut wrong = wire;
    wrong["exit_status"] = json!("7");
    invalid(&ListOrphanedPanes, json!([wrong]));
}

fn ordinary_agent_provider_replies() {
    use yinz_types::agent::provider::{
        AgentHookArtifact, AgentHookBase, AgentInput, AgentProvider, AgentRestart,
    };
    use yinz_types::authoring::PluginCheckReport;
    let first = json!({"kind":"first","executable":"first-agent"});
    let first_typed = AgentProvider {
        kind: "first".into(),
        executable: "first-agent".into(),
        ..Default::default()
    };
    let canonical_provider = |kind, executable, input, restart, hooks| {
        json!({
            "kind":kind,"executable":executable,"aliases":[],
            "launch":{"args":[],"model_args":[],"prompt_args":[],"resume_args":[],"resume_last_args":[],
                "resume_before_args":false,"permissions":{},"permission_descriptions":{},"efforts":{}},
            "restart":restart,"input":input,"hooks":hooks,
        })
    };
    let first_canonical =
        canonical_provider("first", "first-agent", Value::Null, Value::Null, json!([]));
    let restart = json!({"values":[],"switches":[],"inline_values":[],"forbidden_commands":[],"remove_values":[],
        "remove_switches":[],"remove_optional_values":[],"keep_positionals":false,"max_positionals":0});
    let input = |newline: &str| {
        json!({
            "clear_key":"Ctrl c","submit_key":"Enter","submit_delay_ms":100,
            "paste_prefix":"","command_prefixes":["/"],"newline":newline
        })
    };
    for command in [
        CommandType::RegisterAgentProvider,
        CommandType::GetAgentProviders,
    ] {
        typed(command, json!([]), TypedReply::AgentProviders(vec![]));
        typed_with_canonical(
            command,
            json!([first.clone()]),
            json!([first_canonical.clone()]),
            TypedReply::AgentProviders(vec![first_typed.clone()]),
        );
        for (wire_input, newline) in [
            (json!({}), "\n"),
            (json!({"mid_turn":null,"clear_key_mid_turn":false}), "\n"),
            (json!({"newline":"\n"}), "\n"),
            (json!({"newline":"\r"}), "\r"),
            (json!({"newline":"\r\n"}), "\r\n"),
        ] {
            for (base, base_wire) in [
                (AgentHookBase::Config, None),
                (AgentHookBase::Home, Some("home")),
            ] {
                let mut hook = json!({"path":"hooks/a","content":"text","marker":"mark"});
                if let Some(base) = base_wire {
                    hook["base"] = json!(base);
                }
                let wire = json!({"kind":"next","executable":"next-agent","launch":{},"restart":{},
                    "input":wire_input.clone(),"hooks":[hook]});
                let canonical = canonical_provider(
                    "next",
                    "next-agent",
                    input(newline),
                    restart.clone(),
                    json!([{"base":base_wire.unwrap_or("config"),"path":"hooks/a","content":"text","marker":"mark","executable":false}]),
                );
                let expected = AgentProvider {
                    kind: "next".into(),
                    executable: "next-agent".into(),
                    restart: Some(AgentRestart::default()),
                    input: Some(AgentInput {
                        newline: newline.into(),
                        ..Default::default()
                    }),
                    hooks: vec![AgentHookArtifact {
                        base,
                        path: "hooks/a".into(),
                        content: "text".into(),
                        marker: "mark".into(),
                        executable: false,
                    }],
                    ..Default::default()
                };
                typed_with_canonical(
                    command,
                    json!([first.clone(), wire]),
                    json!([first_canonical.clone(), canonical]),
                    TypedReply::AgentProviders(vec![first_typed.clone(), expected]),
                );
            }
        }
        for newline in ["x", "", " "] {
            invalid(
                &command,
                json!([first.clone(),{"kind":"next","executable":"agent","input":{"newline":newline}}]),
            );
            let provider = AgentProvider {
                kind: "next".into(),
                executable: "agent".into(),
                input: Some(AgentInput {
                    newline: newline.into(),
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert!(format!(
                "{:#}",
                encode_typed_reply(
                    &command,
                    TypedReply::AgentProviders(vec![first_typed.clone(), provider])
                )
                .unwrap_err()
            )
            .contains("[1].input.newline"));
        }
        for wire in [
            json!({"kind":"next"}),
            json!({"executable":"agent"}),
            json!({"kind":"next","executable":"agent","input":{"newline":1}}),
            json!({"kind":"next","executable":"agent","launch":[]}),
            json!({"kind":"next","executable":"agent","hooks":[{"path":"x","marker":"mark"}]}),
            json!({"kind":"next","executable":"agent","hooks":[{"path":"x","marker":"mark","content":"text","base":"other"}]}),
        ] {
            invalid(&command, json!([first.clone(), wire]));
        }
    }
    let minimal = json!({"diagnostics":[],"outline":[],"permissions":[],"warnings":[]});
    typed(
        CommandType::CheckPlugin,
        minimal.clone(),
        TypedReply::PluginCheck(PluginCheckReport::default()),
    );
    let mut populated = minimal.clone();
    populated["formatted_source"] = json!("(void)");
    populated["pane"] = json!("headless");
    typed(
        CommandType::CheckPlugin,
        populated,
        TypedReply::PluginCheck(PluginCheckReport {
            formatted_source: Some("(void)".into()),
            pane: Some("headless".into()),
            ..Default::default()
        }),
    );
    let mut report = minimal.clone();
    report["outline"] = json!([{"line":1,"kind":"Define","text":"x"}]);
    report["permissions"] = json!(["ReadApplicationState"]);
    assert_eq!(
        callback_reply(CommandType::CheckPlugin, &report).unwrap(),
        decode_typed_reply(&CommandType::CheckPlugin, report.clone()).unwrap()
    );
    for (path, variant) in [
        ("/outline/0/kind", "Define"),
        ("/permissions/0", "ReadApplicationState"),
    ] {
        let mut wrong = report.clone();
        *wrong.pointer_mut(path).unwrap() = json!({variant:null});
        invalid(&CommandType::CheckPlugin, wrong);
    }
    invalid(&CommandType::CheckPlugin, without(minimal, "diagnostics"));
}

fn check_multipane(mut check: impl FnMut(Value, MultipaneInfo, bool)) {
    for (direction, direction_wire, ratio) in [
        (MultipaneDirection::LeftRight, "LeftRight", 1),
        (MultipaneDirection::TopBottom, "TopBottom", 9999),
        (MultipaneDirection::LeftRight, "LeftRight", 0),
        (MultipaneDirection::LeftRight, "LeftRight", 10000),
    ] {
        check(
            json!({"id":28,"children":[{"Terminal":17},{"Plugin":18}],"x":0,"y":2,"rows":7,
            "columns":10,"split":{"direction":direction_wire,"ratio":ratio}}),
            MultipaneInfo {
                id: MultipaneId(28),
                children: [
                    PaneId::Terminal(TerminalId::new(17)),
                    PaneId::Plugin(PluginId::new(18)),
                ],
                x: 0,
                y: 2,
                rows: 7,
                columns: 10,
                split: MultipaneSplit { direction, ratio },
            },
            (1..=9999).contains(&ratio),
        );
    }
}

pub(super) fn pane_tabs() -> (Value, PaneTabsInfo) {
    let wire = json!({"id":34,"pane_id":{"Plugin":9},"tabs":[{"descriptor":{
        "label":"Files","location":"yinz:strider","configuration":{"a":"b"},"initial_cwd":"/résumé",
        "metadata":{"scope":{"target":null,"$yinz-bytes":"ordinary"}}},
        "plugin_id":9,"terminal_id":7,"state":"Ready"}],"active":0,"bar_focused":[1],"overlay_group":true});
    let native = PaneTabsInfo {
        overlay_group: true,
        id: PaneTabsId(34),
        pane_id: PaneId::Plugin(PluginId::new(9)),
        tabs: vec![PaneTabInfo {
            descriptor: PaneTabDescriptor {
                metadata: [(
                    "scope".into(),
                    json!({"target":null,"$yinz-bytes":"ordinary"}),
                )]
                .into(),
                label: "Files".into(),
                location: "yinz:strider".into(),
                configuration: [("a".into(), "b".into())].into(),
                initial_cwd: Some("/résumé".into()),
            },
            plugin_id: Some(PluginId::new(9)),
            terminal_id: Some(TerminalId::new(7)),
            state: PaneTabLoadState::Ready,
        }],
        active: 0,
        bar_focused: vec![ClientId::new(1)],
    };
    (wire, native)
}

fn check_pane_tabs_shapes(mut check: impl FnMut(Value, Option<PaneTabsInfo>, Value)) {
    let (base, native) = pane_tabs();
    check(base.clone(), Some(native.clone()), base.clone());
    for (path, key, explicit) in [
        ("", "overlay_group", json!(false)),
        ("/tabs/0", "terminal_id", Value::Null),
        ("/tabs/0/descriptor", "initial_cwd", Value::Null),
        ("/tabs/0/descriptor", "metadata", json!({})),
    ] {
        let mut omitted = base.clone();
        omitted
            .pointer_mut(path)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .shift_remove(key)
            .unwrap();
        let mut raw = omitted.clone();
        raw.pointer_mut(path).unwrap()[key] = explicit;
        let mut expected = native.clone();
        match key {
            "overlay_group" => expected.overlay_group = false,
            "terminal_id" => expected.tabs[0].terminal_id = None,
            "initial_cwd" => expected.tabs[0].descriptor.initial_cwd = None,
            "metadata" => expected.tabs[0].descriptor.metadata.clear(),
            _ => unreachable!(),
        }
        check(omitted.clone(), Some(expected.clone()), omitted.clone());
        check(raw, Some(expected), omitted);
        let mut wrong = base.clone();
        wrong.pointer_mut(path).unwrap()[key] = json!([]);
        check(wrong, None, Value::Null);
    }
    for (path, key) in [
        ("/tabs/0", "plugin_id"),
        ("/tabs/0/descriptor", "configuration"),
    ] {
        let mut bad = base.clone();
        bad.pointer_mut(path)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .shift_remove(key)
            .unwrap();
        check(bad, None, Value::Null);
    }
}

#[test]
fn legacy_plugin_ids_limit_default_survives_sdk_decode() {
    let command = CommandType::GetPluginIds;
    let previous = json!({"plugin_id":10,"yinz_pid":20,"initial_cwd":"/home","client_id":3,"hostname":"local","host_id":"host7"});
    let expected = PluginIds {
        plugin_id: PluginId::new(10),
        yinz_pid: yinz_types::internal_ids::ProcessId::new(20),
        initial_cwd: "/home".into(),
        client_id: ClientId::new(3),
        hostname: "local".into(),
        host_id: yinz_types::internal_ids::HostId::new("host7"),
        max_session_name_bytes: None,
        session_incarnation: None,
    };
    let mut canonical = previous.clone();
    canonical["max_session_name_bytes"] = Value::Null;
    typed_with_canonical(
        command,
        previous.clone(),
        canonical.clone(),
        TypedReply::PluginIds(expected.clone()),
    );
    canonical["max_session_name_bytes"] = json!(81);
    typed(
        command,
        canonical,
        TypedReply::PluginIds(PluginIds {
            max_session_name_bytes: Some(81),
            ..expected
        }),
    );
    invalid(&command, without(previous.clone(), "host_id"));
    for (key, value) in [
        ("max_session_name_bytes", json!("81")),
        ("max_session_name_bites", Value::Null),
        ("session_incarnations", Value::Null),
        ("session_incarnation", json!({"legacy_session": "main"})),
        ("session_incarnation", json!({"id": "one", "name": "main"})),
    ] {
        let mut bad = previous.clone();
        bad[key] = value;
        invalid(&command, bad);
    }
}

#[test]
fn plugin_ids_without_an_incarnation_are_the_bytes_that_v0_1_3_sent() {
    let recorded = r#"{"plugin_id":10,"yinz_pid":20,"initial_cwd":"/home","client_id":3,"hostname":"local","host_id":"host7","max_session_name_bytes":81}"#;
    let ids: PluginIds = serde_json::from_str(recorded).unwrap();
    assert_eq!(ids.session_incarnation, None);
    assert_eq!(serde_json::to_string(&ids).unwrap(), recorded);
    typed(
        CommandType::GetPluginIds,
        serde_json::from_str(recorded).unwrap(),
        TypedReply::PluginIds(ids),
    );
}

#[test]
fn plugin_ids_carry_the_session_incarnation() {
    let sent = |incarnation: Value| {
        json!({"plugin_id":10,"yinz_pid":20,"initial_cwd":"/home","client_id":3,
            "hostname":"local","host_id":"host7","max_session_name_bytes":81,
            "session_incarnation":incarnation})
    };
    for (wire, legacy_session) in [
        (json!({"id":"one"}), None),
        (
            json!({"id":"one","legacy_session":"main"}),
            Some("main".into()),
        ),
    ] {
        let mut ids: PluginIds = serde_json::from_value(sent(Value::Null)).unwrap();
        assert_eq!(ids.session_incarnation, None);
        ids.session_incarnation = Some(yinz_types::data::SessionIncarnation {
            id: "one".into(),
            legacy_session,
        });
        typed(
            CommandType::GetPluginIds,
            sent(wire),
            TypedReply::PluginIds(ids),
        );
    }
}

#[test]
fn recorded_legacy_plugin_info_pane_default_survives_sdk_decode() {
    let command = CommandType::GetPluginInfo;
    let older = json!({"pluginId":7,"background":false});
    typed_with_canonical(
        command,
        older.clone(),
        json!({"pluginId":7,"background":false,"pane":null}),
        TypedReply::PluginInfo(Some(PluginInstanceInfo {
            plugin_id: PluginId::new(7),
            background: false,
            pane: None,
        })),
    );
    typed(
        command,
        json!({"pluginId":7,"background":false,"pane":true}),
        TypedReply::PluginInfo(Some(PluginInstanceInfo {
            plugin_id: PluginId::new(7),
            background: false,
            pane: Some(true),
        })),
    );
    typed(command, Value::Null, TypedReply::PluginInfo(None));
    for key in ["pluginId", "background"] {
        invalid(&command, without(older.clone(), key));
    }
    invalid(
        &command,
        json!({"pluginId":7,"background":false,"pane":"true"}),
    );
    invalid(
        &command,
        json!({"pluginId":7,"background":false,"pnae":null}),
    );
}

pub(super) fn inventory(
    current_server_only: bool,
) -> (Value, yinz_types::session_destination::Inventory) {
    use yinz_types::session_destination::{Destination, Entry, Inventory};
    (
        json!({"current_machine":"CurrentServer","entries":[{"destination":{"Remote":"builder"},"name":"work",
            "status":"Running","current":false,"saved":false}],"current_server_only":current_server_only}),
        Inventory {
            current_machine: Destination::CurrentServer,
            entries: vec![Entry {
                destination: Destination::Remote("builder".into()),
                name: Some("work".into()),
                status: "Running".into(),
                current: false,
                saved: false,
            }],
            bookmarks: Vec::new(),
            current_server_only,
            supports_remote_session_listing: false,
            supports_reserved_local_bookmark: false,
        },
    )
}

#[test]
fn legacy_session_inventory_flag_default_survives_sdk_decode() {
    use CommandType::GetSessionInventory;
    let (wire, native) = inventory(false);
    typed_with_canonical(
        GetSessionInventory,
        without(wire.clone(), "current_server_only"),
        wire.clone(),
        TypedReply::Inventory(native),
    );
    let (yes, native) = inventory(true);
    typed(GetSessionInventory, yes, TypedReply::Inventory(native));
    for key in ["entries", "current_machine"] {
        invalid(&GetSessionInventory, without(wire.clone(), key));
    }
    let mut wrong = wire.clone();
    wrong["entries"] = json!([[{"Remote":"builder"},"work","Running",false,false]]);
    invalid(&GetSessionInventory, wrong);
    let mut wrong = wire.clone();
    wrong["current_server_only"] = json!("false");
    invalid(&GetSessionInventory, wrong);
    let mut wrong = without(wire.clone(), "current_server_only");
    wrong["current_server_ony"] = json!(false);
    invalid(&GetSessionInventory, wrong);
    invalid(&GetSessionInventory, json!({"Inventory":wire}));
}

#[test]
fn bookmark_arrays_in_bare_and_tagged_inventory_replies() {
    use yinz_types::session_destination::{Bookmark, ClientReply, Destination};
    use CommandType::{GetSessionInventory, SwitchSessionDestination};

    let (canonical, mut native) = inventory(false);
    let mut wire = canonical.clone();
    for bookmarks in [json!(null), json!({}), json!([{"slot":1}])] {
        wire["bookmarks"] = bookmarks;
        invalid(&GetSessionInventory, wire.clone());
        invalid(&SwitchSessionDestination, json!({"Inventory":wire}));
    }
    wire["bookmarks"] = json!([]);
    typed_with_canonical(
        GetSessionInventory,
        wire.clone(),
        canonical.clone(),
        TypedReply::Inventory(native.clone()),
    );
    typed_with_canonical(
        SwitchSessionDestination,
        json!({"Inventory":wire}),
        json!({"Inventory":canonical}),
        TypedReply::SessionSwitch(ClientReply::Inventory(native.clone())),
    );

    native.supports_reserved_local_bookmark = true;
    wire["supports_reserved_local_bookmark"] = json!(true);
    native.bookmarks.push(Bookmark {
        destination: Destination::Local,
        name: "work".into(),
        slot: 1,
    });
    wire["bookmarks"] = json!([{"destination":"Local","name":"work","slot":1}]);
    typed(
        GetSessionInventory,
        wire.clone(),
        TypedReply::Inventory(native.clone()),
    );
    typed(
        SwitchSessionDestination,
        json!({"Inventory":wire}),
        TypedReply::SessionSwitch(ClientReply::Inventory(native)),
    );
}

#[test]
fn sdk_switch_replies_preserve_forwarded_variants() {
    use yinz_types::session_destination::ClientReply;
    use CommandType::SwitchSessionDestination;
    for (tag, reply) in [
        ("Pending", ClientReply::Pending),
        ("Ready", ClientReply::Ready),
        ("Complete", ClientReply::Complete),
    ] {
        typed(
            SwitchSessionDestination,
            json!(tag),
            TypedReply::SessionSwitch(reply),
        );
    }
    for flag in [false, true] {
        let (wire, native) = inventory(flag);
        typed(
            SwitchSessionDestination,
            json!({"Inventory":wire.clone()}),
            TypedReply::SessionSwitch(ClientReply::Inventory(native)),
        );
        invalid(&SwitchSessionDestination, wire.clone());
        let mut missing = without(wire.clone(), "current_server_only");
        invalid(&SwitchSessionDestination, json!({"Inventory":missing}));
        missing["current_server_ony"] = json!(flag);
        invalid(&SwitchSessionDestination, json!({"Inventory":missing}));
        let mut wrong = wire.clone();
        wrong["current_server_only"] = json!(1);
        invalid(&SwitchSessionDestination, json!({"Inventory":wrong}));
        let mut wrong = wire;
        wrong["entries"] = json!([["CurrentServer", "work", "Running", false, false]]);
        invalid(&SwitchSessionDestination, json!({"Inventory":wrong}));
    }
    invalid(&SwitchSessionDestination, json!("Unknown"));
}

fn node(name: &str) -> yinz_types::configuration::Node {
    yinz_types::configuration::Node {
        name: name.into(),
        arguments: vec![],
        properties: BTreeMap::new(),
        children: vec![],
    }
}

#[test]
fn legacy_project_config_sections_default_survives_sdk_decode() {
    use yinz_types::project_config::{ProjectConfig, Snapshot};
    for command in [
        CommandType::ProjectConfigRead,
        CommandType::ProjectConfigWrite,
    ] {
        let older =
            json!({"root":"/work","source":null,"config":{"default_branch":"main"},"error":null});
        let mut canonical = older.clone();
        canonical["config"]["sections"] = json!({});
        let expected = |sections| {
            TypedReply::ProjectConfig(Snapshot {
                root: "/work".into(),
                source: None,
                config: ProjectConfig {
                    default_branch: Some("main".into()),
                    sections,
                },
                error: None,
            })
        };
        typed_with_canonical(
            command,
            older.clone(),
            canonical.clone(),
            expected(BTreeMap::new()),
        );
        let mut older_node = older.clone();
        older_node["config"]["sections"] =
            json!({"settings":{"name":"settings","children":[{"name":"inner"}]}});
        canonical["config"]["sections"] = json!({"settings":{"name":"settings","arguments":[],"properties":{},"children":[
            {"name":"inner","arguments":[],"properties":{},"children":[]}
        ]}});
        typed_with_canonical(
            command,
            older_node.clone(),
            canonical,
            expected(
                [(
                    "settings".into(),
                    yinz_types::configuration::Node {
                        children: vec![node("inner")],
                        ..node("settings")
                    },
                )]
                .into(),
            ),
        );
        invalid(&command, without(older.clone(), "source"));
        let mut wrong = older.clone();
        wrong["config"] = json!({"sections":{}});
        invalid(&command, wrong);
        let mut wrong = older.clone();
        wrong["config"]["sections"] = json!([]);
        invalid(&command, wrong);
        let mut wrong = older_node;
        wrong["config"]["sections"]["settings"]["children"] =
            json!([{"name":"inner","properties":false}]);
        invalid(&command, wrong);
    }
}

#[test]
fn sdk_configuration_snapshots_keep_typed_nodes_and_open_json() {
    use yinz_types::configuration::{
        ActionPropertyValue, ConfigurationSetting, ConfigurationSnapshot, Patch,
    };
    let marker = json!({"$yinz-bytes":"not binary","arguments":null,"children":[{"metadata":42}]});
    let mut canonical = json!({
        "revision":"9","catalog":[{"name":"opacity","label":"Opacity","kind":"number","choices":[],
            "minimum":null,"maximum":100,"help":"value","timing":"Live"}],
        "saved":[{"name":"simple","arguments":[],"properties":{},"children":[]}],
        "clients":{"7":[{"name":"client","arguments":[],"properties":{},"children":[]}]},
        "overrides":[{"reset":false,"path":["opacity"],"node":{"name":"override","arguments":[],"properties":{},"children":[]}}],
        "notice":"","actions":[],"action_properties":{"Action":{"code":true}},
        "action_children":{"Action":[{"name":"child","arguments":[],"properties":{},"children":[]}]},
        "sections":["ui"],"section_timing":{"ui":"Live"},
        "templates":{"ui/*":[{"name":"template","arguments":[marker.clone()],"properties":{"children":marker.clone()},
            "children":[{"name":"nested","arguments":[],"properties":{},"children":[]}]}]}
    });
    let snapshot = ConfigurationSnapshot {
        revision: "9".into(),
        catalog: vec![ConfigurationSetting {
            name: "opacity".into(),
            label: "Opacity".into(),
            kind: "number".into(),
            choices: vec![],
            minimum: None,
            maximum: Some(100),
            help: "value".into(),
            timing: "Live".into(),
            path: vec![],
            default: String::new(),
            category: String::new(),
            range: None,
        }],
        saved: vec![node("simple")],
        clients: [("7".into(), vec![node("client")])].into(),
        overrides: vec![Patch {
            reset: false,
            path: vec!["opacity".into()],
            node: Some(node("override")),
        }],
        notice: String::new(),
        actions: vec![],
        action_properties: [(
            "Action".into(),
            [("code".into(), ActionPropertyValue::Bool(true))].into(),
        )]
        .into(),
        action_children: [("Action".into(), vec![node("child")])].into(),
        sections: vec!["ui".into()],
        section_timing: [("ui".into(), "Live".into())].into(),
        managed: vec![],
        templates: [(
            "ui/*".into(),
            vec![yinz_types::configuration::Node {
                arguments: vec![marker.clone()],
                properties: [("children".into(), marker)].into(),
                children: vec![node("nested")],
                ..node("template")
            }],
        )]
        .into(),
    };
    let mut older = canonical.clone();
    older["saved"] = json!([{"name":"simple"}]);
    older["clients"]["7"] = json!([{"name":"client"}]);
    older["action_children"]["Action"] = json!([{"name":"child"}]);
    older["overrides"] = json!([{"path":["opacity"],"node":{"name":"override"}}]);
    older["templates"]["ui/*"][0]["children"] = json!([{"name":"nested"}]);
    for command in [
        CommandType::InspectConfiguration,
        CommandType::EditConfiguration,
    ] {
        typed_with_canonical(
            command,
            older.clone(),
            canonical.clone(),
            TypedReply::Configuration(snapshot.clone()),
        );
        typed(
            command,
            canonical.clone(),
            TypedReply::Configuration(snapshot.clone()),
        );
        for wrong in [json!(null), json!("false"), json!(0)] {
            let mut wire = older.clone();
            wire["overrides"][0]["reset"] = wrong;
            invalid(&command, wire);
        }
        for key in ["path", "node"] {
            let mut wire = older.clone();
            wire["overrides"][0] = without(wire["overrides"][0].clone(), key);
            invalid(&command, wire);
        }
        for (key, value) in [
            ("arguments", json!({})),
            ("properties", json!([])),
            ("children", json!(false)),
            ("unknown", Value::Null),
        ] {
            let mut wire = older.clone();
            wire["overrides"][0]["node"][key] = value;
            invalid(&command, wire);
        }
        invalid(&command, without(older.clone(), "templates"));
        let mut wire = older.clone();
        wire["templates"]["ui/*"] = json!({});
        invalid(&command, wire);
        let mut wire = older.clone();
        wire["catalog"][0] = without(wire["catalog"][0].clone(), "minimum");
        invalid(&command, wire);
        for (key, value) in [
            ("path", json!("opacity")),
            ("default", json!(82)),
            ("category", json!(["Appearance"])),
            ("range", json!([0.5])),
        ] {
            let mut wire = older.clone();
            wire["catalog"][0][key] = value;
            invalid(&command, wire);
        }
        let mut wire = older.clone();
        wire["managed"] = json!(["opacity"]);
        invalid(&command, wire);
    }
    canonical["overrides"] = json!([{"reset":true,"path":["opacity"],"node":null}]);
    let snapshot = ConfigurationSnapshot {
        overrides: vec![Patch {
            reset: true,
            path: vec!["opacity".into()],
            node: None,
        }],
        ..snapshot
    };
    for command in [
        CommandType::InspectConfiguration,
        CommandType::EditConfiguration,
    ] {
        typed(
            command,
            canonical.clone(),
            TypedReply::Configuration(snapshot.clone()),
        );
    }
}

#[test]
fn arrange_panes_replies_null() {
    typed(CommandType::ArrangePanes, json!(null), TypedReply::Unit(()));
    for wire in [json!(true), json!({}), json!("refused")] {
        invalid(&CommandType::ArrangePanes, wire);
    }
}

#[test]
fn guarded_rebind_outcomes() {
    use yinz_types::data::RebindOutcome::*;
    let command = CommandType::RebindKeysGuarded;
    for (wire, outcome) in [
        (json!("Applied"), Applied),
        (json!("Saved"), Saved),
        (
            json!({"Conflict":{"reason":"changed"}}),
            Conflict {
                reason: "changed".into(),
            },
        ),
        (
            json!({"AppliedNotSaved":{"file_path":null,"reason":"full"}}),
            AppliedNotSaved {
                file_path: None,
                reason: "full".into(),
            },
        ),
    ] {
        typed(command, wire, TypedReply::Rebind(outcome));
    }
    // A unit reply is not an outcome.
    for wire in [
        json!(null),
        json!(true),
        json!("Conflict"),
        json!({"Saved":{}}),
    ] {
        invalid(&command, wire);
    }
}

#[test]
fn recorded_legacy_pick_request_survives_sdk_decode() {
    use yinz_types::pick::{PickKind, PickOptions, PickRequest};
    use CommandType::Pick;
    let older = json!({"options":{"kind":"file","roots":null,"extensions":null,"hidden":false,"recursive":true,"timeoutMs":null},"cwd":"/work"});
    let canonical = json!({"options":{"kind":"file","roots":null,"extensions":null,"hidden":false,"timeoutMs":null},"cwd":"/work"});
    let request = PickRequest {
        cwd: "/work".into(),
        options: PickOptions {
            kind: PickKind::File,
            roots: None,
            extensions: None,
            hidden: Some(false),
            timeout_ms: None,
        },
    };
    for recursive in [json!(true), json!(false), Value::Null] {
        let mut wire = older.clone();
        wire["options"]["recursive"] = recursive;
        typed_with_canonical(
            Pick,
            wire.clone(),
            canonical.clone(),
            TypedReply::Pick(Some(request.clone())),
        );
        assert_eq!(
            decode_reply(&Pick, wire.clone()).unwrap(),
            SuccessReply::Json(wire)
        );
    }
    typed(
        Pick,
        canonical.clone(),
        TypedReply::Pick(Some(request.clone())),
    );
    typed(Pick, Value::Null, TypedReply::Pick(None));
    let mut minimal = canonical.clone();
    minimal["options"]["hidden"] = Value::Null;
    typed_with_canonical(
        Pick,
        json!({"options":{"kind":"file"},"cwd":"/work"}),
        minimal,
        TypedReply::Pick(Some(PickRequest {
            options: PickOptions {
                hidden: None,
                ..request.options.clone()
            },
            ..request.clone()
        })),
    );
    let mut current = canonical.clone();
    current["options"]["roots"] = json!(["/résumé"]);
    current["options"]["extensions"] = json!(["rs"]);
    let selected = PickRequest {
        options: PickOptions {
            roots: Some(vec!["/résumé".into()]),
            extensions: Some(vec!["rs".into()]),
            ..request.options.clone()
        },
        ..request.clone()
    };
    typed(
        Pick,
        current.clone(),
        TypedReply::Pick(Some(selected.clone())),
    );
    let mut multi = current.clone();
    multi["options"]["roots"] = json!(["/second", "/first", "/second"]);
    let decoded = decode_typed_reply(&Pick, multi).unwrap();
    assert_eq!(
        decoded,
        TypedReply::Pick(Some(PickRequest {
            options: PickOptions {
                roots: Some(vec!["/second".into(), "/first".into(), "/second".into()]),
                ..selected.options
            },
            ..selected
        }))
    );
    assert!(encode_typed_reply(&Pick, decoded).is_err());
    for (key, wrong) in [
        ("recursive", json!("true")),
        ("recursive", json!(1)),
        ("recursive", json!([])),
        ("recursive", json!({})),
        ("recursiv", json!(true)),
        ("extra", Value::Null),
        ("hidden", json!(1)),
        ("roots", json!([])),
        ("roots", json!([""])),
        ("roots", json!(["/nul\0"])),
        ("roots", json!("root")),
        ("extensions", json!(["."])),
        ("timeoutMs", json!("10")),
    ] {
        let mut wire = older.clone();
        wire["options"][key] = wrong;
        invalid(&Pick, wire);
    }
    for key in ["options", "cwd"] {
        invalid(&Pick, without(older.clone(), key));
    }
    let mut missing_kind = older.clone();
    missing_kind["options"] = without(missing_kind["options"].clone(), "kind");
    invalid(&Pick, missing_kind);
    let mut wrong = canonical.clone();
    wrong["recursive"] = Value::Null;
    invalid(&Pick, wrong);
    let mut wrong = current;
    wrong["options"]["kind"] = json!("directory");
    invalid(&Pick, wrong);
    for recursive in [json!(true), Value::Null] {
        let mut options = canonical["options"].clone();
        assert!(crate::decode_command(
            json!({"Pick":{"Start":{"options":options.clone(),"request_id":"test"}}})
        )
        .is_ok());
        options["recursive"] = recursive;
        assert!(crate::decode_command(
            json!({"Pick":{"Start":{"options":options,"request_id":"test"}}})
        )
        .is_err());
    }
}

#[test]
fn sdk_cell_pixel_size_enforces_projection_bounds() {
    use yinz_types::pane_size::SizeInPixels;
    use CommandType::GetCellPixelSize;
    typed(
        GetCellPixelSize,
        Value::Null,
        TypedReply::CellPixelSize(None),
    );
    typed(
        GetCellPixelSize,
        json!({"width":1,"height":4294967295_u64}),
        TypedReply::CellPixelSize(Some(SizeInPixels {
            width: 1,
            height: usize::try_from(u32::MAX).unwrap(),
        })),
    );
    for axis in ["width", "height"] {
        for value in [0, 4294967296_u64] {
            let mut bad = json!({"width":1,"height":1});
            bad[axis] = json!(value);
            invalid(&GetCellPixelSize, bad);
            if let Ok(value) = usize::try_from(value) {
                let size = if axis == "width" {
                    SizeInPixels {
                        width: value,
                        height: 1,
                    }
                } else {
                    SizeInPixels {
                        width: 1,
                        height: value,
                    }
                };
                assert!(encode_typed_reply(
                    &GetCellPixelSize,
                    TypedReply::CellPixelSize(Some(size))
                )
                .is_err());
            }
        }
    }
}

pub(super) fn tab() -> (Value, TabInfo) {
    use yinz_types::tab_bar::TabGroupInfo;
    (
        json!({"group":{"id":4,"name":"Work"},"position":1,"name":"Source","active":true,"panes_to_hide":0,
            "is_fullscreen_active":false,"is_sync_panes_active":false,"are_floating_panes_visible":true,
            "other_focused_clients":[7],"other_focused_client_slots":[1,null,10],
            "active_swap_layout_name":null,"is_swap_layout_dirty":false,
            "viewport_rows":4294967295_u64,"viewport_columns":0,"display_area_rows":5,"display_area_columns":7,
            "selectable_tiled_panes_count":2,"selectable_floating_panes_count":1,"tab_id":12,"incarnation":"tab-lifetime",
            "has_bell_notification":false,"is_flashing_bell":false}),
        TabInfo {
            group: Some(TabGroupInfo {
                id: 4,
                name: "Work".into(),
            }),
            position: TabPosition::new(1),
            name: "Source".into(),
            active: true,
            are_floating_panes_visible: true,
            other_focused_clients: vec![ClientId::new(7)],
            other_focused_client_slots: vec![
                Some(yinz_types::multiplayer::ColorSlot::new(1).unwrap()),
                None,
                Some(yinz_types::multiplayer::ColorSlot::new(10).unwrap()),
            ],
            viewport_rows: RowCount::new(usize::try_from(u32::MAX).unwrap()),
            display_area_rows: RowCount::new(5),
            display_area_columns: ColumnCount::new(7),
            selectable_tiled_panes_count: 2,
            selectable_floating_panes_count: 1,
            tab_id: TabId::new(12),
            incarnation: Some("tab-lifetime".into()),
            ..Default::default()
        },
    )
}

type ProjectionField<T> = (&'static str, fn(&mut T, usize));

fn check_tab_shapes(mut check: impl FnMut(Value, Option<TabInfo>, Value)) {
    let (wire, native) = tab();
    check(wire.clone(), Some(native.clone()), wire.clone());
    for (key, value) in [
        ("group", Value::Null),
        ("other_focused_client_slots", json!([])),
        ("incarnation", Value::Null),
    ] {
        let omitted = without(wire.clone(), key);
        let mut explicit = omitted.clone();
        explicit[key] = value;
        let mut expected = native.clone();
        match key {
            "group" => expected.group = None,
            "incarnation" => expected.incarnation = None,
            _ => expected.other_focused_client_slots.clear(),
        }
        check(omitted.clone(), Some(expected.clone()), omitted.clone());
        check(explicit, Some(expected), omitted);
    }
    for (key, value) in [
        ("group", json!({"id":4})),
        ("incarnation", json!(4)),
        ("other_focused_client_slots", json!({})),
        ("other_focused_client_slots", Value::Null),
        ("other_focused_client_slots", json!([0])),
        ("other_focused_client_slots", json!([11])),
        ("other_focused_client_slots", json!(["1"])),
        ("extra", Value::Null),
    ] {
        let mut bad = wire.clone();
        bad[key] = value;
        check(bad, None, Value::Null);
    }
    check(without(wire, "active_swap_layout_name"), None, Value::Null);
}

#[test]
fn sdk_tab_info_enforces_projection_bounds() {
    use CommandType::GetTabInfo;
    typed(GetTabInfo, Value::Null, TypedReply::TabInfo(None));
    check_tab_shapes(|wire, tab, canonical| {
        if let Some(tab) = tab {
            typed_with_canonical(GetTabInfo, wire, canonical, TypedReply::TabInfo(Some(tab)));
        } else {
            invalid(&GetTabInfo, wire);
        }
    });
    let (wire, native) = tab();
    let setters: [ProjectionField<TabInfo>; 9] = [
        ("tab_id", |tab, value| tab.tab_id = TabId::new(value)),
        ("position", |tab, value| {
            tab.position = TabPosition::new(value)
        }),
        ("viewport_rows", |tab, value| {
            tab.viewport_rows = RowCount::new(value)
        }),
        ("viewport_columns", |tab, value| {
            tab.viewport_columns = ColumnCount::new(value)
        }),
        ("display_area_rows", |tab, value| {
            tab.display_area_rows = RowCount::new(value)
        }),
        ("display_area_columns", |tab, value| {
            tab.display_area_columns = ColumnCount::new(value)
        }),
        ("panes_to_hide", |tab, value| tab.panes_to_hide = value),
        ("selectable_tiled_panes_count", |tab, value| {
            tab.selectable_tiled_panes_count = value
        }),
        ("selectable_floating_panes_count", |tab, value| {
            tab.selectable_floating_panes_count = value
        }),
    ];
    for (field, set) in setters {
        let mut bad = wire.clone();
        bad[field] = json!(4294967296_u64);
        invalid(&GetTabInfo, bad);
        if let Ok(value) = usize::try_from(4294967296_u64) {
            let mut tab = native.clone();
            set(&mut tab, value);
            assert!(format!(
                "{:#}",
                encode_typed_reply(&GetTabInfo, TypedReply::TabInfo(Some(tab))).unwrap_err()
            )
            .contains(field));
        }
    }
}

pub(super) fn pane() -> (Value, PaneInfo) {
    use yinz_types::{
        command::PaneTarget,
        data::{PaneInfoGeometry, PaneInfoProcess, PaneInfoRect},
    };
    let wire = json!({
        "metadata":{},"id":7,"is_plugin":false,"is_focused":false,"is_fullscreen":false,"is_floating":false,
        "is_suppressed":false,"is_stack_list_member":false,"title":"Terminal","exited":false,"exit_status":null,
        "is_held":false,"restart_error":null,"pane_x":0,"pane_content_x":1,"pane_y":0,"pane_content_y":1,
        "pane_rows":4294967295_u64,"pane_content_rows":20,"pane_columns":40,"pane_content_columns":38,
        "cursor_coordinates_in_pane":[3,4],"terminal_command":null,"plugin_url":null,"is_selectable":false,
        "index_in_pane_group":{},"default_fg":null,"default_bg":null,"cwd":null,"host":null,
        "target":{"Bubblewrap":{"root":"/données"}},"agent":null
    });
    let native = PaneInfo {
        id: PaneId::Terminal(TerminalId::new(7)),
        title: "Terminal".into(),
        geometry: PaneInfoGeometry {
            outer: PaneInfoRect {
                rows: RowCount::new(usize::try_from(u32::MAX).unwrap()),
                columns: ColumnCount::new(40),
                ..Default::default()
            },
            content: PaneInfoRect {
                x: Column::new(1),
                y: Row::new(1),
                rows: RowCount::new(20),
                columns: ColumnCount::new(38),
            },
            cursor: Some((3, 4).into()),
        },
        process: PaneInfoProcess {
            target: PaneTarget::Bubblewrap {
                root: "/données".into(),
            },
            ..Default::default()
        },
        ..Default::default()
    };
    (wire, native)
}

pub(super) fn sessions() -> (Value, SessionListSnapshot) {
    let (pane_wire, pane) = pane();
    let (tab_wire, tab) = tab();
    let peer_wire = json!({
        "name":"peer","tabs":[],"panes":{"panes":{}},"connected_clients":0,
        "is_current_session":false,"available_layouts":[],"plugins":{},"tab_history":{},"pane_history":{},
        "creation_time":{"secs":0,"nanos":0}
    });
    let work_wire = json!({
        "name":"work","tabs":[tab_wire.clone(),tab_wire],"panes":{"panes":{"0":[pane_wire.clone()],"3":[pane_wire]}},
        "connected_clients":4294967295_u64,"is_current_session":true,
        "available_layouts":[{"BuiltIn":"default"}],"plugins":{"2":{"location":"yinz:strider","configuration":{}}},
        "tab_history":{"9":[12]},"pane_history":{"9":[{"Terminal":7}]},
        "creation_time":{"secs":18446744073709551615_u64,"nanos":0}
    });
    let peer = SessionInfo {
        name: yinz_types::internal_ids::SessionName::new("peer"),
        ..Default::default()
    };
    let work = SessionInfo {
        name: yinz_types::internal_ids::SessionName::new("work"),
        tabs: vec![tab.clone(), tab],
        panes: PaneManifest {
            panes: [
                (TabPosition::new(0), vec![pane.clone()]),
                (TabPosition::new(3), vec![pane]),
            ]
            .into(),
        },
        connected_clients: usize::try_from(u32::MAX).unwrap(),
        is_current_session: true,
        available_layouts: vec![yinz_types::data::LayoutInfo::BuiltIn("default".into())],
        plugins: [(
            PluginId::new(2),
            yinz_types::data::PluginInfo {
                location: "yinz:strider".into(),
                configuration: BTreeMap::new(),
            },
        )]
        .into(),
        tab_history: [(ClientId::new(9), vec![TabId::new(12)])].into(),
        pane_history: [(ClientId::new(9), vec![PaneId::Terminal(TerminalId::new(7))])].into(),
        creation_time: Duration::from_secs(u64::MAX),
        ..Default::default()
    };
    (
        json!({"live_sessions":[peer_wire,work_wire],"resurrectable_sessions":[
            ["zero",{"secs":0,"nanos":0}],["archive",{"secs":18446744073709551615_u64,"nanos":0}]
        ]}),
        SessionListSnapshot {
            live_sessions: vec![peer, work],
            resurrectable_sessions: vec![
                (
                    yinz_types::internal_ids::SessionName::new("zero"),
                    Duration::ZERO,
                ),
                (
                    yinz_types::internal_ids::SessionName::new("archive"),
                    Duration::from_secs(u64::MAX),
                ),
            ],
        },
    )
}

const LATER_PANE: &str = "/live_sessions/1/panes/panes/3/0";

fn later_pane(sessions: &mut SessionListSnapshot) -> &mut PaneInfo {
    &mut sessions.live_sessions[1]
        .panes
        .panes
        .get_mut(&TabPosition::new(3))
        .unwrap()[0]
}

#[test]
fn recorded_legacy_pane_defaults_survive_sdk_decode() {
    use CommandType::*;
    let (wire, pane) = pane();
    typed_with_canonical(
        GetPaneInfo,
        without(wire.clone(), "metadata"),
        wire.clone(),
        TypedReply::PaneInfo(Some(pane)),
    );
    for field in [
        "title",
        "target",
        "is_stack_list_member",
        "cursor_coordinates_in_pane",
        "agent",
    ] {
        invalid(&GetPaneInfo, without(wire.clone(), field));
    }
    let mut wrong = wire;
    wrong["metadata"] = Value::Null;
    invalid(&GetPaneInfo, wrong);
    let (mut canonical, mut snapshot) = sessions();
    let native = json!({"agent":{"source":null},"$yinz-bytes":"kept"});
    canonical["live_sessions"][1]["panes"]["panes"]["0"][0]["metadata"] =
        json!({"literal":native.clone()});
    snapshot.live_sessions[1]
        .panes
        .panes
        .get_mut(&TabPosition::new(0))
        .unwrap()[0]
        .metadata
        .insert("literal".into(), native);
    let mut older = canonical.clone();
    let old_pane = older.pointer_mut(LATER_PANE).unwrap();
    *old_pane = without(old_pane.clone(), "metadata");
    typed_with_canonical(
        GetSessionList,
        older.clone(),
        canonical,
        TypedReply::SessionList(snapshot),
    );
    let old_pane = older.pointer_mut(LATER_PANE).unwrap();
    *old_pane = without(old_pane.clone(), "is_stack_list_member");
    invalid(&GetSessionList, older);
}

fn check_nested_pane_shapes(mut check: impl FnMut(Value, Option<PaneInfo>, Value)) {
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState, AgentWaitReason};
    let (base, native) = pane();
    check(base.clone(), Some(native.clone()), base.clone());
    let mut plugin_wire = base.clone();
    plugin_wire["id"] = json!(9);
    plugin_wire["is_plugin"] = json!(true);
    let plugin_pane = PaneInfo {
        id: PaneId::Plugin(PluginId::new(9)),
        ..native.clone()
    };
    check_pane_tabs_shapes(|group, typed, canonical_group| {
        let mut raw = plugin_wire.clone();
        raw["pane_tabs"] = group;
        let mut canonical = plugin_wire.clone();
        canonical["pane_tabs"] = canonical_group;
        check(
            raw,
            typed.map(|group| PaneInfo {
                pane_tabs: Some(group),
                ..plugin_pane.clone()
            }),
            canonical,
        );
    });
    check_multipane(|wire, multipane, valid| {
        let mut raw = base.clone();
        raw["multipane"] = wire;
        check(
            raw.clone(),
            valid.then(|| PaneInfo {
                multipane: Some(multipane),
                ..native.clone()
            }),
            raw,
        );
    });
    for key in [
        "pane_tabs",
        "multipane",
        "display_title",
        "process_serial",
        "last_agent_session_id",
        "last_hook_at_ms",
    ] {
        let mut raw = base.clone();
        raw[key] = Value::Null;
        check(raw, Some(native.clone()), base.clone());
        let mut raw = base.clone();
        raw[key] = json!([]);
        check(raw, None, Value::Null);
    }
    let fields = json!({"kind":"codex","state":"Busy","source":"Spawned","detail":null,"waiting_on":null,
        "wait_needs_a_person":false,"cwd":null,"session_id":null,"run_id":null});
    let defaulted = AgentInfo {
        kind: "codex".into(),
        state: AgentState::Busy,
        source: AgentSource::Spawned,
        detail: None,
        waiting_on: None,
        wait_reason: None,
        wait_needs_a_person: false,
        cwd: None,
        session_id: None,
        run_id: None,
    };
    let mut canonical = base.clone();
    canonical["agent"] = fields.clone();
    let mut expected = native.clone();
    expected.process.agent = Some(defaulted.clone());
    let mut raw = canonical.clone();
    raw["agent_settings"] = json!({"model":null,"effort":null});
    check(raw.clone(), Some(expected.clone()), canonical.clone());
    raw["agent_settings"]["model"] = json!("gpt-5");
    expected.process.agent_settings.model = Some("gpt-5".into());
    check(raw.clone(), Some(expected), raw.clone());
    raw["agent_settings"]["extra"] = json!(true);
    check(raw, None, Value::Null);
    for agent in [
        json!({"kind":"codex","state":"Busy"}),
        json!({
            "kind":"codex","state":"Busy","source":"Spawned","detail":null,"waiting_on":null,
            "wait_needs_a_person":false,"cwd":null,"session_id":null,"run_id":null,"wait_reason":null
        }),
    ] {
        let mut raw = base.clone();
        raw["agent"] = agent;
        let mut expected = native.clone();
        expected.process.agent = Some(defaulted.clone());
        check(raw, Some(expected), canonical.clone());
    }
    let mut populated = canonical.clone();
    for (key, value) in [
        ("detail", json!("detail")),
        ("waiting_on", json!("tool")),
        ("cwd", json!("/work")),
        ("session_id", json!("conversation")),
        ("run_id", json!("run")),
        ("source", json!("Reported")),
        ("wait_needs_a_person", json!(true)),
        ("wait_reason", json!("permission")),
    ] {
        populated["agent"][key] = value;
    }
    let agent = AgentInfo {
        detail: Some("detail".into()),
        waiting_on: Some("tool".into()),
        cwd: Some("/work".into()),
        session_id: Some("conversation".into()),
        run_id: Some("run".into()),
        source: AgentSource::Reported,
        wait_needs_a_person: true,
        wait_reason: Some(AgentWaitReason::Permission),
        ..defaulted
    };
    let mut expected = native.clone();
    expected.process.agent = Some(agent.clone());
    check(populated.clone(), Some(expected.clone()), populated.clone());
    for key in [
        "source",
        "detail",
        "waiting_on",
        "cwd",
        "session_id",
        "run_id",
        "wait_needs_a_person",
        "wait_reason",
    ] {
        let mut raw = populated.clone();
        raw["agent"] = without(raw["agent"].clone(), key);
        let mut canonical = raw.clone();
        if key != "wait_reason" {
            canonical["agent"][key] = fields[key].clone();
        }
        let mut expected = expected.clone();
        let mut agent = agent.clone();
        match key {
            "source" => agent.source = AgentSource::Spawned,
            "detail" => agent.detail = None,
            "waiting_on" => agent.waiting_on = None,
            "cwd" => agent.cwd = None,
            "session_id" => agent.session_id = None,
            "run_id" => agent.run_id = None,
            "wait_needs_a_person" => agent.wait_needs_a_person = false,
            "wait_reason" => agent.wait_reason = None,
            _ => unreachable!(),
        }
        expected.process.agent = Some(agent);
        check(raw, Some(expected), canonical);
    }
    for key in ["kind", "state"] {
        let mut bad = populated.clone();
        bad["agent"] = without(bad["agent"].clone(), key);
        check(bad, None, Value::Null);
    }
    for (key, value) in [
        ("wait_reason", json!("Permission")),
        ("source", Value::Null),
        ("wait_needs_a_person", Value::Null),
        ("cwd", json!(false)),
        ("extra", Value::Null),
    ] {
        let mut bad = populated.clone();
        bad["agent"][key] = value;
        check(bad, None, Value::Null);
    }
    check(without(base.clone(), "agent"), None, Value::Null);
    let mut time = base.clone();
    time["last_hook_at_ms"] = json!(-7);
    let mut timed = native.clone();
    timed.process.last_hook_at_ms = Some(-7);
    check(time.clone(), Some(timed), time);
    check_program_status_shapes(|view, native_view, valid| {
        let mut raw = base.clone();
        raw["program_status"] = view;
        let mut expected = native.clone();
        let mut canonical = raw.clone();
        if native_view.is_empty() {
            canonical = without(canonical, "program_status");
        }
        expected.process.program_status = native_view;
        if valid {
            check(raw, Some(expected), canonical);
        } else {
            check(raw, None, Value::Null);
        }
    });
}

fn check_program_status_shapes(
    mut check: impl FnMut(Value, yinz_types::program_status::ProgramStatusView, bool),
) {
    use yinz_types::program_status::{
        BlockedKind, ProgramState, ProgramStatusRecord, ProgramStatusView,
    };
    let wire_record = |state, kind, progress| {
        json!({"id":null,"state":state,"kind":kind,"progress":progress,
        "app":null,"title":"working","msg":"details","updated_ms":18446744073709551615_u64})
    };
    let typed_record = |state, kind, progress| ProgramStatusRecord {
        state,
        kind,
        progress,
        title: Some("working".into()),
        msg: Some("details".into()),
        updated_ms: u64::MAX,
        ..Default::default()
    };
    let peer_wire = wire_record(Some("Idle"), None::<&str>, None::<u8>);
    let peer = typed_record(Some(ProgramState::Idle), None, None);
    check(
        json!({"records":[],"current":null}),
        ProgramStatusView::default(),
        true,
    );
    check(
        json!({"records":[peer_wire.clone()],"current":null}),
        ProgramStatusView {
            records: vec![peer.clone()],
            current: None,
        },
        true,
    );
    for (state, tag) in [
        (ProgramState::Idle, "Idle"),
        (ProgramState::Working, "Working"),
        (ProgramState::Done, "Done"),
        (ProgramState::Blocked, "Blocked"),
        (ProgramState::Error, "Error"),
    ] {
        for (kind, kind_tag) in [
            (None, None),
            (Some(BlockedKind::Question), Some("Question")),
            (Some(BlockedKind::Permission), Some("Permission")),
            (Some(BlockedKind::Auth), Some("Auth")),
        ] {
            for progress in [None, Some(0), Some(100), Some(101)] {
                let valid = (kind.is_none() || state == ProgramState::Blocked)
                    && progress.is_none_or(|p| {
                        p <= 100 && matches!(state, ProgramState::Working | ProgramState::Blocked)
                    });
                let wire = wire_record(Some(tag), kind_tag, progress);
                let record = typed_record(Some(state), kind, progress);
                check(
                    json!({"records":[peer_wire.clone()],"current":wire}),
                    ProgramStatusView {
                        records: vec![peer.clone()],
                        current: Some(record.clone()),
                    },
                    valid,
                );
                check(
                    json!({"records":[peer_wire.clone(),wire],"current":peer_wire.clone()}),
                    ProgramStatusView {
                        records: vec![peer.clone(), record],
                        current: Some(peer.clone()),
                    },
                    valid,
                );
            }
        }
    }
    for bad in [
        without(peer_wire.clone(), "progress"),
        without(peer_wire.clone(), "state"),
        without(peer_wire.clone(), "updated_ms"),
        wire_record(None, None, None),
        wire_record(Some("clear"), None, None),
        wire_record(Some("idle"), None, None),
        wire_record(Some("Blocked"), Some("auth"), None),
        json!([]),
        Value::Null,
    ] {
        check(
            json!({"records":[peer_wire.clone(),bad],"current":peer_wire.clone()}),
            ProgramStatusView::default(),
            false,
        );
        if !bad.is_null() {
            check(
                json!({"records":[peer_wire.clone()],"current":bad}),
                ProgramStatusView::default(),
                false,
            );
        }
    }
    for progress in [json!(-1), json!(0.7), json!(256), json!("1")] {
        let mut bad = wire_record(Some("Working"), None, None);
        bad["progress"] = progress;
        check(
            json!({"records":[peer_wire.clone(),bad],"current":peer_wire}),
            ProgramStatusView::default(),
            false,
        );
    }
    for bad in [
        Value::Null,
        json!("view"),
        json!({"records":[]}),
        json!({"current":null}),
        json!({"records":[peer_wire.clone()]}),
        json!({"records":{},"current":null}),
    ] {
        check(bad, ProgramStatusView::default(), false);
    }
}

fn check_invalid_native_pane(mut check: impl FnMut(PaneInfo, &str)) {
    use yinz_types::{
        command::PaneTarget,
        program_status::{BlockedKind, ProgramState, ProgramStatusRecord},
    };
    let (_, pane) = pane();
    for (state, kind, progress, field) in [
        (None, None, None, "state"),
        (Some(ProgramState::Working), None, Some(101), "progress"),
        (Some(ProgramState::Blocked), None, Some(101), "progress"),
        (Some(ProgramState::Idle), None, Some(1), "progress"),
        (Some(ProgramState::Done), None, Some(1), "progress"),
        (Some(ProgramState::Error), None, Some(1), "progress"),
        (
            Some(ProgramState::Idle),
            Some(BlockedKind::Permission),
            None,
            "kind",
        ),
        (
            Some(ProgramState::Working),
            Some(BlockedKind::Question),
            None,
            "kind",
        ),
        (
            Some(ProgramState::Done),
            Some(BlockedKind::Auth),
            None,
            "kind",
        ),
        (
            Some(ProgramState::Error),
            Some(BlockedKind::Auth),
            None,
            "kind",
        ),
    ] {
        let record = ProgramStatusRecord {
            state,
            kind,
            progress,
            ..Default::default()
        };
        let mut invalid = pane.clone();
        invalid.process.program_status.current = Some(record.clone());
        check(invalid, &format!("program_status.current: {field}"));
        let mut invalid = pane.clone();
        invalid.process.program_status.records = vec![
            ProgramStatusRecord {
                state: Some(ProgramState::Idle),
                ..Default::default()
            },
            record,
        ];
        check(invalid, &format!("program_status.records[1]: {field}"));
    }
    check_multipane(|_, multipane, valid| {
        if !valid {
            check(
                PaneInfo {
                    multipane: Some(multipane),
                    ..pane.clone()
                },
                "multipane: split.ratio",
            );
        }
    });
    #[cfg(unix)]
    {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt, path::PathBuf};
        let mut invalid = pane.clone();
        let (_, group) = pane_tabs();
        invalid.pane_tabs = Some(group);
        let path = || PathBuf::from(OsString::from_vec(b"/work/\xff".to_vec()));
        let mut invalid_cwd = invalid.clone();
        invalid_cwd.pane_tabs.as_mut().unwrap().tabs[0]
            .descriptor
            .initial_cwd = Some(path());
        check(invalid_cwd, "descriptor.initial_cwd");
        invalid.process.target = PaneTarget::Bubblewrap { root: path() };
        check(invalid, "target.Bubblewrap.root");
    }
}

fn collision_keys() -> (ClientId, ClientId, ClientId) {
    (
        ClientId::new(7),
        ClientId::for_attachment(7, AttachmentGeneration([1; 16])),
        ClientId::for_attachment(7, AttachmentGeneration([2; 16])),
    )
}

fn assert_encode_error(command: &CommandType, reply: TypedReply, fields: &[&str]) {
    let error = format!("{:#}", encode_typed_reply(command, reply).unwrap_err());
    assert!(
        error.starts_with(&format!("encoding {command} success reply:")),
        "{error}"
    );
    for field in fields {
        assert!(error.contains(field), "{error} lacks {field}");
    }
}

#[test]
fn sdk_pane_info_enforces_projection_bounds() {
    use CommandType::GetPaneInfo;
    typed(GetPaneInfo, Value::Null, TypedReply::PaneInfo(None));
    check_nested_pane_shapes(|wire, pane, canonical| {
        if let Some(pane) = pane {
            typed_with_canonical(
                GetPaneInfo,
                wire,
                canonical,
                TypedReply::PaneInfo(Some(pane)),
            );
        } else {
            invalid(&GetPaneInfo, wire);
        }
    });
    check_invalid_native_pane(|pane, field| {
        assert_encode_error(&GetPaneInfo, TypedReply::PaneInfo(Some(pane)), &[field])
    });
    let (wire, native) = pane();
    let mut no_cursor = wire.clone();
    no_cursor["cursor_coordinates_in_pane"] = Value::Null;
    let mut hidden = native.clone();
    hidden.geometry.cursor = None;
    typed(GetPaneInfo, no_cursor, TypedReply::PaneInfo(Some(hidden)));
    let max = if usize::BITS == 64 {
        9223372036854775807_u64
    } else {
        4294967295_u64
    };
    let mut edge_cursor = wire.clone();
    edge_cursor["cursor_coordinates_in_pane"] = json!([max, 0]);
    let mut edge = native.clone();
    edge.geometry.cursor = Some((usize::try_from(max).unwrap(), 0).into());
    typed(GetPaneInfo, edge_cursor, TypedReply::PaneInfo(Some(edge)));
    let setters: [ProjectionField<PaneInfo>; 8] = [
        ("pane_x", |pane, n| pane.geometry.outer.x = Column::new(n)),
        ("pane_y", |pane, n| pane.geometry.outer.y = Row::new(n)),
        ("pane_rows", |pane, n| {
            pane.geometry.outer.rows = RowCount::new(n)
        }),
        ("pane_columns", |pane, n| {
            pane.geometry.outer.columns = ColumnCount::new(n)
        }),
        ("pane_content_x", |pane, n| {
            pane.geometry.content.x = Column::new(n)
        }),
        ("pane_content_y", |pane, n| {
            pane.geometry.content.y = Row::new(n)
        }),
        ("pane_content_rows", |pane, n| {
            pane.geometry.content.rows = RowCount::new(n)
        }),
        ("pane_content_columns", |pane, n| {
            pane.geometry.content.columns = ColumnCount::new(n)
        }),
    ];
    for (field, set) in setters {
        let mut bad = wire.clone();
        bad[field] = json!(4294967296_u64);
        invalid(&GetPaneInfo, bad);
        if let Ok(value) = usize::try_from(4294967296_u64) {
            let mut pane = native.clone();
            set(&mut pane, value);
            assert_encode_error(&GetPaneInfo, TypedReply::PaneInfo(Some(pane)), &[field]);
        }
    }
    let mut bad = wire.clone();
    bad["index_in_pane_group"] = json!({"7":4294967296_u64});
    invalid(&GetPaneInfo, bad);
    if let Ok(value) = usize::try_from(4294967296_u64) {
        let mut pane = native.clone();
        pane.index_in_pane_group.insert(ClientId::new(7), value);
        assert_encode_error(
            &GetPaneInfo,
            TypedReply::PaneInfo(Some(pane)),
            &["index_in_pane_group"],
        );
    }
    for index in [0, 1] {
        let mut bad = wire.clone();
        bad["cursor_coordinates_in_pane"][index] = json!(9223372036854775808_u64);
        invalid(&GetPaneInfo, bad);
        if let Ok(value) = usize::try_from(9223372036854775808_u64) {
            let mut pane = native.clone();
            pane.geometry.cursor = Some(if index == 0 { (value, 4) } else { (3, value) }.into());
            assert_encode_error(
                &GetPaneInfo,
                TypedReply::PaneInfo(Some(pane)),
                &["cursor_coordinates_in_pane"],
            );
        }
    }
    let (plain, first, second) = collision_keys();
    for keys in [[plain, first], [first, second]] {
        let mut pane = native.clone();
        pane.index_in_pane_group = [(keys[0], 1), (keys[1], 2)].into();
        assert_eq!(pane.index_in_pane_group.len(), 2);
        assert_encode_error(
            &GetPaneInfo,
            TypedReply::PaneInfo(Some(pane)),
            &["index_in_pane_group", "client ID 7"],
        );
    }
    for (keys, indices) in [
        (vec![first], json!({"7":1})),
        (vec![plain, ClientId::new(8)], json!({"7":1,"8":2})),
    ] {
        let mut expected = wire.clone();
        expected["index_in_pane_group"] = indices;
        let mut pane = native.clone();
        pane.index_in_pane_group = keys.iter().copied().zip(1..).collect();
        assert_eq!(
            encode_typed_reply(&GetPaneInfo, TypedReply::PaneInfo(Some(pane))).unwrap(),
            expected
        );
        let mut pane = native.clone();
        pane.index_in_pane_group = keys
            .into_iter()
            .map(|k| ClientId::new(k.get()))
            .zip(1..)
            .collect();
        assert_eq!(
            decode_typed_reply(&GetPaneInfo, expected).unwrap(),
            TypedReply::PaneInfo(Some(pane))
        );
    }
}

#[test]
fn sdk_scrollback_enforces_projection_bounds() {
    use CommandType::GetPaneScrollback;
    let (wire, native) = scrollback();
    let mut maximum_wire = wire.clone();
    let mut maximum = native.clone();
    let (column, lo, hi) = if usize::BITS == 64 {
        (
            9223372036854775807_u64,
            -9223372036854775808_i64,
            9223372036854775807_i64,
        )
    } else {
        (4294967295_u64, -2147483648_i64, 2147483647_i64)
    };
    maximum_wire["cursor"] = json!([column, column]);
    maximum_wire["selected_text"] =
        json!({"start":{"line":lo,"column":column},"end":{"line":hi,"column":column}});
    let column = usize::try_from(column).unwrap();
    maximum.cursor = Some((column, column).into());
    maximum.selected_text = Some(SelectedText {
        start: Position {
            line: Line::new(isize::try_from(lo).unwrap()),
            column: Column::new(column),
        },
        end: Position {
            line: Line::new(isize::try_from(hi).unwrap()),
            column: Column::new(column),
        },
    });
    typed(
        GetPaneScrollback,
        maximum_wire,
        TypedReply::Scrollback(Some(maximum)),
    );
    for path in [
        "/cursor/0",
        "/cursor/1",
        "/selected_text/start/column",
        "/selected_text/end/column",
    ] {
        for wrong in [json!(9223372036854775808_u64), json!(-1)] {
            let mut bad = wire.clone();
            *bad.pointer_mut(path).unwrap() = wrong;
            invalid(&GetPaneScrollback, bad);
        }
    }
    for path in ["/selected_text/start/line", "/selected_text/end/line"] {
        for wrong in [
            json!(9223372036854775808_u64),
            serde_json::from_str("-9223372036854775809").unwrap(),
        ] {
            let mut bad = wire.clone();
            *bad.pointer_mut(path).unwrap() = wrong;
            invalid(&GetPaneScrollback, bad);
        }
    }
    let mut missing = wire.clone();
    missing["selected_text"] = Value::Null;
    typed(
        GetPaneScrollback,
        missing,
        TypedReply::Scrollback(Some(PaneContents {
            selected_text: None,
            ..native.clone()
        })),
    );
    let mut hidden = wire;
    hidden["cursor"] = Value::Null;
    typed(
        GetPaneScrollback,
        hidden,
        TypedReply::Scrollback(Some(PaneContents {
            cursor: None,
            ..native.clone()
        })),
    );
    if let Ok(too_wide) = usize::try_from(9223372036854775808_u64) {
        let mut bad = native.clone();
        bad.cursor = Some((too_wide, 2).into());
        assert_encode_error(
            &GetPaneScrollback,
            TypedReply::Scrollback(Some(bad)),
            &["cursor[0]"],
        );
        let mut bad = native;
        bad.selected_text.as_mut().unwrap().end.column = Column::new(too_wide);
        assert_encode_error(
            &GetPaneScrollback,
            TypedReply::Scrollback(Some(bad)),
            &["selected_text.end.column"],
        );
    }
}

#[test]
fn sdk_session_list_enforces_nested_projection_bounds() {
    use CommandType::GetSessionList;
    let (wire, native) = sessions();
    typed(
        GetSessionList,
        wire.clone(),
        TypedReply::SessionList(native.clone()),
    );
    typed(
        GetSessionList,
        json!({"live_sessions":[],"resurrectable_sessions":[]}),
        TypedReply::SessionList(SessionListSnapshot::default()),
    );
    invalid(&GetSessionList, Value::Null);
    check_tab_shapes(|tab_wire, tab, canonical_tab| {
        let mut raw = wire.clone();
        raw["live_sessions"][1]["tabs"][1] = tab_wire;
        if let Some(tab) = tab {
            let mut expected = native.clone();
            expected.live_sessions[1].tabs[1] = tab;
            let mut canonical = wire.clone();
            canonical["live_sessions"][1]["tabs"][1] = canonical_tab;
            typed_with_canonical(
                GetSessionList,
                raw,
                canonical,
                TypedReply::SessionList(expected),
            );
        } else {
            invalid(&GetSessionList, raw);
        }
    });
    check_nested_pane_shapes(|pane_wire, pane, canonical_pane| {
        let mut raw = wire.clone();
        *raw.pointer_mut(LATER_PANE).unwrap() = pane_wire;
        if let Some(pane) = pane {
            let mut expected = native.clone();
            *later_pane(&mut expected) = pane;
            let mut canonical = wire.clone();
            *canonical.pointer_mut(LATER_PANE).unwrap() = canonical_pane;
            typed_with_canonical(
                GetSessionList,
                raw,
                canonical,
                TypedReply::SessionList(expected),
            );
        } else {
            invalid(&GetSessionList, raw);
        }
    });
    check_invalid_native_pane(|pane, field| {
        let mut snapshot = native.clone();
        *later_pane(&mut snapshot) = pane;
        assert_encode_error(
            &GetSessionList,
            TypedReply::SessionList(snapshot),
            &["live_sessions[1].panes.panes.3[0]", field],
        );
    });

    for (path, nanos) in [
        ("/live_sessions/1/creation_time", 314),
        ("/resurrectable_sessions/1/1", 999),
    ] {
        for invalid_nanos in [nanos, 1_000_000_000] {
            let mut raw = wire.clone();
            *raw.pointer_mut(path).unwrap() = json!({"secs":19,"nanos":invalid_nanos});
            invalid(&GetSessionList, raw);
        }
        let mut snapshot = native.clone();
        if path.starts_with("/live_sessions") {
            snapshot.live_sessions[1].creation_time = Duration::new(19, nanos);
        } else {
            snapshot.resurrectable_sessions[1].1 = Duration::new(19, nanos);
        }
        assert_encode_error(
            &GetSessionList,
            TypedReply::SessionList(snapshot),
            &["nanos"],
        );
    }
    for (path, field) in [
        ("/live_sessions/1/connected_clients", "connected_clients"),
        ("/live_sessions/1/tab_history/9/0", "tab_history"),
        ("/live_sessions/1/tabs/1/tab_id", "tab_id"),
        ("/live_sessions/1/panes/panes/3/0/pane_rows", "pane_rows"),
    ] {
        let mut raw = wire.clone();
        *raw.pointer_mut(path).unwrap() = json!(4294967296_u64);
        invalid(&GetSessionList, raw);
        if let Ok(n) = usize::try_from(4294967296_u64) {
            let mut snapshot = native.clone();
            match field {
                "connected_clients" => snapshot.live_sessions[1].connected_clients = n,
                "tab_history" => {
                    snapshot.live_sessions[1]
                        .tab_history
                        .get_mut(&ClientId::new(9))
                        .unwrap()[0] = TabId::new(n)
                },
                "tab_id" => snapshot.live_sessions[1].tabs[1].tab_id = TabId::new(n),
                "pane_rows" => later_pane(&mut snapshot).geometry.outer.rows = RowCount::new(n),
                _ => unreachable!(),
            }
            assert_encode_error(
                &GetSessionList,
                TypedReply::SessionList(snapshot),
                &["live_sessions[1]", field],
            );
        }
    }
    let mut raw = wire.clone();
    let map = raw["live_sessions"][1]["panes"]["panes"]
        .as_object_mut()
        .unwrap();
    let moved = map.shift_remove("3").unwrap();
    map.insert("4294967296".into(), moved);
    invalid(&GetSessionList, raw);
    if let Ok(n) = usize::try_from(4294967296_u64) {
        let mut snapshot = native.clone();
        let map = &mut snapshot.live_sessions[1].panes.panes;
        let moved = map.remove(&TabPosition::new(3)).unwrap();
        map.insert(TabPosition::new(n), moved);
        assert_encode_error(
            &GetSessionList,
            TypedReply::SessionList(snapshot),
            &["live_sessions[1]", "panes.panes tab position"],
        );
    }
    let mut raw = wire.clone();
    raw.pointer_mut(LATER_PANE).unwrap()["cursor_coordinates_in_pane"] =
        json!([3, 9223372036854775808_u64]);
    invalid(&GetSessionList, raw);
    if let Ok(n) = usize::try_from(9223372036854775808_u64) {
        let mut snapshot = native.clone();
        later_pane(&mut snapshot).geometry.cursor = Some((3, n).into());
        assert_encode_error(
            &GetSessionList,
            TypedReply::SessionList(snapshot),
            &[
                "live_sessions[1].panes.panes.3[0]",
                "cursor_coordinates_in_pane[1]",
            ],
        );
    }
    session_client_key_projections(&wire, &native);
}

fn session_client_key_projections(wire: &Value, native: &SessionListSnapshot) {
    use CommandType::GetSessionList;
    let (plain, first, second) = collision_keys();
    for (field, path) in [
        (
            "index_in_pane_group",
            "/live_sessions/1/panes/panes/3/0/index_in_pane_group",
        ),
        ("tab_history", "/live_sessions/1/tab_history"),
        ("pane_history", "/live_sessions/1/pane_history"),
    ] {
        let update = |snapshot: &mut SessionListSnapshot, keys: &[ClientId]| match field {
            "index_in_pane_group" => {
                let map = &mut later_pane(snapshot).index_in_pane_group;
                *map = keys.iter().copied().zip(1..).collect();
                assert_eq!(map.len(), keys.len());
            },
            "tab_history" => {
                let map = &mut snapshot.live_sessions[1].tab_history;
                *map = keys
                    .iter()
                    .copied()
                    .zip([vec![TabId::new(12)], vec![TabId::new(13)]])
                    .collect();
                assert_eq!(map.len(), keys.len());
            },
            "pane_history" => {
                let map = &mut snapshot.live_sessions[1].pane_history;
                *map = keys
                    .iter()
                    .copied()
                    .zip([
                        vec![PaneId::Terminal(TerminalId::new(7))],
                        vec![PaneId::Plugin(PluginId::new(8))],
                    ])
                    .collect();
                assert_eq!(map.len(), keys.len());
            },
            _ => unreachable!(),
        };
        for keys in [[plain, first], [first, second]] {
            let mut snapshot = native.clone();
            update(&mut snapshot, &keys);
            let scope = if field == "index_in_pane_group" {
                "live_sessions[1].panes.panes.3[0]"
            } else {
                "live_sessions[1]"
            };
            assert_encode_error(
                &GetSessionList,
                TypedReply::SessionList(snapshot),
                &[scope, field, "client ID 7"],
            );
        }
        for keys in [vec![first], vec![plain, ClientId::new(8)]] {
            let (first, second) = match field {
                "index_in_pane_group" => (json!(1), json!(2)),
                "tab_history" => (json!([12]), json!([13])),
                "pane_history" => (json!([{"Terminal":7}]), json!([{"Plugin":8}])),
                _ => unreachable!(),
            };
            let mut canonical = wire.clone();
            *canonical.pointer_mut(path).unwrap() = if keys.len() == 1 {
                json!({"7":first})
            } else {
                json!({"7":first,"8":second})
            };
            let mut snapshot = native.clone();
            update(&mut snapshot, &keys);
            assert_eq!(
                encode_typed_reply(&GetSessionList, TypedReply::SessionList(snapshot)).unwrap(),
                canonical
            );
            let keys = keys
                .into_iter()
                .map(|key| ClientId::new(key.get()))
                .collect::<Vec<_>>();
            let mut snapshot = native.clone();
            update(&mut snapshot, &keys);
            assert_eq!(
                decode_typed_reply(&GetSessionList, canonical).unwrap(),
                TypedReply::SessionList(snapshot)
            );
        }
    }
}

#[test]
fn byte_reply_envelopes_validate_ordinary_fields() {
    use CommandType::*;
    let file = json!({"$yinz-bytes":"AID/"});
    typed_with_canonical(
        FsRead,
        json!([0, 128, 255]),
        file.clone(),
        TypedReply::FsRead(vec![0, 128, 255]),
    );
    typed(FsRead, file, TypedReply::FsRead(vec![0, 128, 255]));
    invalid(&FsRead, Value::Null);
    invalid(&FsRead, json!({"contents":[0,128,255]}));
    for cursor in [None, Some(13)] {
        let raw = json!({"columns":["value"],"rows":[[{"Blob":[128]}]],"truncated":false,"next_cursor":cursor});
        let canonical = json!({"columns":["value"],"rows":[[{"Blob":{"$yinz-bytes":"gA=="}}]],"truncated":false,"next_cursor":cursor});
        let native = DataRows {
            columns: vec!["value".into()],
            rows: vec![vec![DataValue::Blob(vec![128])]],
            truncated: false,
            next_cursor: cursor.map(DataRowId::new),
        };
        let positional = json!([["value"],[[{"Blob":{"$yinz-bytes":"gA=="}}]],false,cursor]);
        for wire in [raw.clone(), canonical.clone(), positional.clone()] {
            typed_with_canonical(
                DataFetch,
                wire,
                canonical.clone(),
                TypedReply::DataFetch(native.clone()),
            );
        }
        let watch = json!({"watch_id":7,"rows":canonical.clone()});
        for wire in [
            json!([7, raw.clone()]),
            json!({"watch_id":7,"rows":positional.clone()}),
            json!([7, positional]),
        ] {
            typed_with_canonical(
                DataWatch,
                wire,
                watch.clone(),
                TypedReply::DataWatch(DataWatchHandle {
                    watch_id: DataWatchId::new(7),
                    rows: native.clone(),
                }),
            );
        }
        let missing = without(raw.clone(), "next_cursor");
        let mut typo = missing.clone();
        typo["next_curser"] = json!(cursor);
        let mut extra = raw.clone();
        extra["next_curser"] = json!(cursor);
        let mut wrong = raw.clone();
        wrong["next_cursor"] = json!("13");
        let mut field = raw;
        field["truncated"] = json!("false");
        for shape in [missing, typo, extra, wrong, field] {
            invalid(&DataFetch, shape.clone());
            invalid(&DataWatch, json!({"watch_id":7,"rows":shape}));
        }
    }
    let attr = json!({"name":"bytes","kind":"Blob","indexed":false,"full_text":false,"unique":false,
        "required":false,"default":{"Blob":{"$yinz-bytes":"gA=="}}});
    let def = json!({"name":"files","version":1,"attrs":[attr.clone()]});
    let catalog = json!([{"namespace":"private","owner_plugin":"file:own","def":def.clone()}]);
    let expected = || {
        TypedReply::DataCatalog(vec![DataEntityInfo {
            namespace: "private".into(),
            owner_plugin: "file:own".into(),
            def: EntityDef::new("files", 1)
                .attr(AttrDef::new("bytes", AttrKind::Blob).default(DataValue::Blob(vec![128]))),
        }])
    };
    typed(DataCatalog, catalog.clone(), expected());
    typed_with_canonical(
        DataCatalog,
        json!([["private","file:own",["files",1,[
            ["bytes","Blob",false,false,false,false,{"Blob":[128]}]
        ]]]]),
        catalog.clone(),
        expected(),
    );
    for (key, value) in [
        ("indexed", json!("false")),
        ("default", json!({"Blob":[],"extra":true})),
        ("extra", json!(true)),
    ] {
        let mut wrong = catalog.clone();
        wrong[0]["def"]["attrs"][0][key] = value;
        invalid(&DataCatalog, wrong);
    }
    let mut missing = catalog;
    missing[0]["def"]["attrs"][0] = without(attr, "default");
    invalid(&DataCatalog, missing);
    let git = json!({"host":"remote","cwd":"/src","exit_code":128,"metadata":{"$yinz-bytes":"AID/"},"config":{"$yinz-bytes":"/w=="}});
    let native = || TypedReply::GitProbe(Some(probe(vec![0, 128, 255], vec![255])));
    typed(GetPaneGitProbe, git.clone(), native());
    typed_with_canonical(
        GetPaneGitProbe,
        json!(["remote","/src",128,{"$yinz-bytes":"AID/"},[255]]),
        git.clone(),
        native(),
    );
    typed(GetPaneGitProbe, Value::Null, TypedReply::GitProbe(None));
    invalid(&GetPaneGitProbe, without(git.clone(), "exit_code"));
    let mut wrong = git;
    wrong["unexpected"] = Value::Null;
    invalid(&GetPaneGitProbe, wrong);
}

fn exact_decode_error(command: &CommandType, wire: Value, expected: &str) {
    assert_eq!(
        format!("{:#}", decode_reply(command, wire.clone()).unwrap_err()),
        expected
    );
    assert_eq!(
        format!("{:#}", decode_typed_reply(command, wire).unwrap_err()),
        expected
    );
}

#[test]
fn legacy_positional_byte_replies_keep_exact_decode_errors() {
    use CommandType::*;
    for wire in [
        json!([[], [], false]),
        json!([["value"],[[{"Blob":{"$yinz-bytes":"gA=="}}]],false]),
    ] {
        exact_decode_error(&DataFetch,wire,
            "decoding DataFetch success reply: decoding fetch rows: invalid length 3, expected struct DataRows with 4 elements");
    }
    for (command,wire,expected) in [
        (DataWatch,json!([13]),"decoding DataWatch success reply: decoding watch handle: invalid length 1, expected struct DataWatchHandle with 2 elements"),
        (DataCatalog,json!([["private"]]),"decoding DataCatalog success reply: decoding catalog entities: invalid length 1, expected struct DataEntityInfo with 3 elements"),
        (GetPaneGitProbe,json!(["remote","/src",0,[]]),"decoding GetPaneGitProbe success reply: decoding Git probe: invalid length 4, expected struct PaneGitProbe with 5 elements"),
    ] { exact_decode_error(&command,wire,expected); }
    invalid(&DataFetch, json!([[], [], false, null, null]));
}

#[test]
fn legacy_reply_byte_fields_keep_exact_decode_errors() {
    exact_decode_error(&CommandType::GetPaneGitProbe,
        json!({"host":"remote","cwd":false,"exit_code":null,"metadata":[256],"config":[]}),
        "decoding GetPaneGitProbe success reply: binary slot GitMetadata: decoding typed byte field: invalid value: integer `256`, expected u8");
}

fn revised_byte_reply(reply: SuccessReply) -> TypedReply {
    match reply {
        SuccessReply::FsRead(bytes) => TypedReply::FsRead(bytes),
        SuccessReply::DataFetch(rows) => TypedReply::DataFetch(rows),
        SuccessReply::DataWatch(handle) => TypedReply::DataWatch(handle),
        SuccessReply::DataCatalog(catalog) => TypedReply::DataCatalog(catalog),
        SuccessReply::GetPaneGitProbe(probe) => TypedReply::GitProbe(probe),
        SuccessReply::Json(_) => panic!("expected byte fixture"),
    }
}

#[test]
fn typed_reply_slot_budgets_preserve_legacy_rules() {
    use crate::reply::decode_with_limit;
    for (index, command) in KINDS.iter().enumerate() {
        let (first, second) = match command {
            CommandType::FsRead => (vec![128; 3], vec![]),
            CommandType::GetPaneGitProbe => (vec![128; 3], vec![255; 3]),
            _ => (vec![128], vec![255; 2]),
        };
        let payload = || populated(index, first.clone(), second.clone());
        let wire = encode_typed_reply(command, revised_byte_reply(payload())).unwrap();
        assert_eq!(
            decode_with_limit(command, wire.clone(), 3).unwrap(),
            payload()
        );
        assert_eq!(
            decode_typed_reply(command, wire).unwrap(),
            revised_byte_reply(payload())
        );
        let mut oversized = legacy_wire(&payload());
        *oversized.pointer_mut(PATHS[index][0]).unwrap() = json!([0, 1, 2, 3]);
        let error = format!(
            "{:#}",
            decode_with_limit(command, oversized, 3).unwrap_err()
        );
        assert!(
            error.ends_with("binary payload exceeds 3 decoded bytes"),
            "{error}"
        );
    }
}

#[test]
fn large_typed_reply_budget() {
    use CommandType::DataFetch;
    let payload = || TypedReply::DataFetch(rows(vec![128], vec![255; MAX_BYTES - 1]));
    let wire = encode_typed_reply(&DataFetch, payload()).unwrap();
    assert_eq!(wire["rows"][0][0]["Blob"], json!({"$yinz-bytes":"gA=="}));
    assert_eq!(decode_typed_reply(&DataFetch, wire).unwrap(), payload());
    let err = encode_typed_reply(
        &DataFetch,
        TypedReply::DataFetch(rows(vec![128], vec![255; MAX_BYTES])),
    )
    .unwrap_err();
    assert_eq!(format!("{err:#}"),"encoding DataFetch success reply: binary slot RowBlob: binary payload exceeds 67108864 decoded bytes");
}

#[test]
fn large_typed_data_fetch_byte_budget_precedes_nonfinite_real() {
    let value = DataRows {
        columns: vec!["real".into(), "first".into(), "last".into()],
        rows: vec![vec![
            DataValue::Real(f64::NAN),
            DataValue::Blob(vec![128]),
            DataValue::Blob(vec![255; MAX_BYTES]),
        ]],
        truncated: false,
        next_cursor: None,
    };
    let err =
        encode_typed_reply(&CommandType::DataFetch, TypedReply::DataFetch(value)).unwrap_err();
    assert_eq!(format!("{err:#}"),"encoding DataFetch success reply: binary slot RowBlob: binary payload exceeds 67108864 decoded bytes");
}

#[test]
fn typed_data_replies_reject_nonfinite_reals() {
    use CommandType::*;
    let rows = |real| DataRows {
        columns: vec!["blob".into(), "real".into()],
        rows: vec![
            vec![DataValue::Blob(vec![128]), DataValue::Int(4)],
            vec![DataValue::Blob(vec![]), DataValue::Real(real)],
        ],
        truncated: false,
        next_cursor: None,
    };
    let catalog = |real| {
        vec![DataEntityInfo {
            namespace: "private".into(),
            owner_plugin: "file:own".into(),
            def: EntityDef::new("records", 1)
                .attr(AttrDef::new("blob", AttrKind::Blob).default(DataValue::Blob(vec![128])))
                .attr(AttrDef::new("real", AttrKind::Real).default(DataValue::Real(real))),
        }]
    };
    let row_wire = json!({"columns":["blob","real"],"rows":[[{"Blob":{"$yinz-bytes":"gA=="}},{"Int":4}],
        [{"Blob":{"$yinz-bytes":""}},{"Real":-1.5}]],"truncated":false,"next_cursor":null});
    let catalog_wire = json!([{"namespace":"private","owner_plugin":"file:own","def":{"name":"records","version":1,"attrs":[
        {"name":"blob","kind":"Blob","indexed":false,"full_text":false,"unique":false,"required":false,"default":{"Blob":{"$yinz-bytes":"gA=="}}},
        {"name":"real","kind":"Real","indexed":false,"full_text":false,"unique":false,"required":false,"default":{"Real":-1.5}}
    ]}}]);
    for (kind, wire, path, context) in [
        (
            DataFetch,
            row_wire.clone(),
            "/rows/1/1/Real",
            "rows[1][1].Real",
        ),
        (
            DataWatch,
            json!({"watch_id":10,"rows":row_wire}),
            "/rows/rows/1/1/Real",
            "rows.rows[1][1].Real",
        ),
        (
            DataCatalog,
            catalog_wire,
            "/0/def/attrs/1/default/Real",
            "[0].def.attrs[1].default.Real",
        ),
    ] {
        let reply = |real| match kind {
            DataFetch => SuccessReply::DataFetch(rows(real)),
            DataWatch => SuccessReply::DataWatch(DataWatchHandle {
                watch_id: DataWatchId::new(10),
                rows: rows(real),
            }),
            DataCatalog => SuccessReply::DataCatalog(catalog(real)),
            _ => unreachable!(),
        };
        typed(kind, wire.clone(), revised_byte_reply(reply(-1.5)));
        let mut legacy = wire;
        *legacy.pointer_mut(path).unwrap() = Value::Null;
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_encode_error(
                &kind,
                revised_byte_reply(reply(bad)),
                &[context, "Real must be finite"],
            );
            assert_eq!(encode_reply(&kind, reply(bad)).unwrap(), legacy);
        }
        let old_error = decode_reply(&kind, legacy.clone()).unwrap_err();
        assert!(format!("{old_error:#}").contains("expected f64"));
        assert_eq!(
            format!("{:#}", decode_typed_reply(&kind, legacy).unwrap_err()),
            format!("{old_error:#}")
        );
    }
}

#[test]
fn host_projection_checks_selected_models_and_preserves_native_values() {
    use crate::{encode_host_reply, encode_typed_reply, LaunchReply, TypedReply};
    use CommandType::*;
    for (kind, wrong) in [
        (GetPaneScrollback, TypedReply::Unit(())),
        (Subscribe, TypedReply::Scrollback(None)),
        (
            OpenCommandPane,
            TypedReply::Launch(LaunchReply::NullablePlugin(None)),
        ),
        (GetPaneGitProbe, TypedReply::FsRead(vec![])),
        (FsRead, TypedReply::GitProbe(None)),
    ] {
        assert!(encode_host_reply(&kind, wrong).is_err());
    }
    let rows = || {
        TypedReply::DataFetch(DataRows {
            columns: vec!["real".into()],
            rows: vec![vec![DataValue::Real(f64::INFINITY)]],
            truncated: false,
            next_cursor: None,
        })
    };
    assert_eq!(
        encode_host_reply(&DataFetch, rows()).unwrap(),
        json!({"columns":["real"],"rows":[[{"Real":null}]],"truncated":false,"next_cursor":null})
    );
    assert!(encode_typed_reply(&DataFetch, rows()).is_err());
}
