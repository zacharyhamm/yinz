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

fn rows(first: Vec<u8>, second: Vec<u8>) -> DataRows {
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

fn catalog(first: Vec<u8>, second: Vec<u8>) -> Vec<DataEntityInfo> {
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

fn watch(rows: DataRows) -> DataWatchHandle {
    DataWatchHandle {
        rows,
        watch_id: DataWatchId::new(12),
    }
}

fn probe(metadata: Vec<u8>, config: Vec<u8>) -> PaneGitProbe {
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
    assert!(format!(
        "{:#}",
        encode_reply(&FsRead, SuccessReply::Json(literal.clone())).unwrap_err()
    )
    .contains("kind FsRead does not accept Json payload"));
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
