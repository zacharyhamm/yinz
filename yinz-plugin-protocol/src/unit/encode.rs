use crate::{
    decode_command, encode::REJECT_PROJECTION, encode_command, legacy_wire_tests as fixtures,
};
use serde_json::{json, Value};
use yinz_types::{
    compact_bytes::MAX_BYTES,
    data::{PaneId, PluginCommand},
    input::actions::Action,
    plugin_data::{AttrDef, DataValue, EntityDef, FetchRequest, Mutation, Pred},
    units::FractionalSeconds,
};

#[path = "encode_metadata.rs"]
mod metadata;

const SMALL: usize = 3;

fn bytes(len: usize) -> Vec<u8> {
    let mut bytes = vec![255; len];
    if !bytes.is_empty() {
        bytes[0] = 0;
        bytes[len - 1] = 128;
    }
    bytes
}

fn assert_bytes(actual: &[u8], len: usize) {
    assert_eq!(actual.len(), len);
    if len != 0 {
        assert_eq!(actual[0], 0);
        assert_eq!(actual[len - 1], 128);
        assert!(actual[1..len - 1].iter().all(|byte| *byte == 255));
    }
}

fn assert_compact(value: &Value, len: usize) {
    let object = value.as_object().expect("compact byte object");
    assert_eq!(object.len(), 1);
    let encoded = object["$yinz-bytes"].as_str().expect("base64 string");
    assert_eq!(encoded.len(), len.div_ceil(3) * 4);
    match len {
        0 => assert_eq!(encoded, ""),
        SMALL => assert_eq!(encoded, "AP+A"),
        MAX_BYTES => {
            assert!(encoded.starts_with("AP//"));
            assert!(encoded.ends_with("gA=="));
        },
        _ => unreachable!("unexpected compact fixture length"),
    }
}

fn check_bytes(
    template: Value,
    path: &str,
    compact: bool,
    len: usize,
    extract: fn(&mut PluginCommand) -> &mut Vec<u8>,
) {
    // The template describes the literal wire path and all neighboring metadata.
    // Install the bytes in the typed command, then consume the wire before checking
    // the decoded bytes. Large legacy arrays are never cloned.
    let control: PluginCommand = serde_json::from_value(template).unwrap();
    let mut command = control.clone();
    *extract(&mut command) = bytes(len);
    let wire = encode_command(command).unwrap();
    let leaf = wire.pointer(path).unwrap();
    if compact {
        assert_compact(leaf, len);
    } else {
        let array = leaf.as_array().expect("legacy numeric array");
        assert_eq!(array.len(), len);
        if !array.is_empty() {
            assert_eq!(array[0], 0);
            assert_eq!(array[1], 255);
            assert_eq!(array[len - 1], 128);
        }
    }
    let mut decoded = decode_command(wire).unwrap();
    assert_bytes(&std::mem::take(extract(&mut decoded)), len);
    assert_eq!(decoded, control);
}

fn round_trip(command: PluginCommand) -> Value {
    let wire = encode_command(command.clone()).unwrap();
    assert_eq!(decode_command(wire.clone()).unwrap(), command);
    wire
}

#[test]
fn bare_tags_and_opaque_marker_lookalikes() {
    assert_eq!(round_trip(PluginCommand::GetPluginIds), "GetPluginIds");
    assert_eq!(round_trip(PluginCommand::HideSelf), "HideSelf");
    let opaque = json!({"Write":{"nested":[{"$yinz-bytes":"AID/"},{"$yinz-bytes":"!"}]}});
    let wire = round_trip(PluginCommand::SetPaneMetadata(
        PaneId::from_legacy(5, false),
        "tag".into(),
        opaque.clone(),
    ));
    assert_eq!(
        wire,
        json!({"SetPaneMetadata":[{"Terminal":5},"tag",opaque]})
    );
}

#[cfg(unix)]
#[test]
fn invalid_utf8_path_returns_a_command_serde_error() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};
    let error = encode_command(PluginCommand::FsWrite {
        path: OsString::from_vec(vec![b'/', 255]).into(),
        contents: bytes(SMALL),
        append: true,
        create_dirs: false,
    })
    .unwrap_err();
    assert_eq!(error.to_string(), "encode FsWrite");
    assert!(format!("{error:#}").contains("invalid UTF-8"));
}

fn wrap(mut action: Action, count: usize) -> Action {
    for _ in 0..count {
        action = Action::SkipConfirm {
            action: Box::new(action),
        };
    }
    action
}

#[test]
fn bare_compact_run_action_encodes_seventy_wrappers() {
    crate::command_tests::with_deep_serde_stack(|| {
        let action = Action::SearchInput {
            input: bytes(SMALL),
        };
        let command = PluginCommand::RunAction(
            wrap(action.clone(), 70),
            [("trace".into(), "deep".into())].into(),
        );
        let wire = encode_command(command).unwrap();
        let path = format!(
            "/RunAction/0{}/SearchInput/input",
            "/SkipConfirm/action".repeat(70)
        );
        assert_compact(wire.pointer(&path).unwrap(), SMALL);
        assert_eq!(wire["RunAction"][1], json!({"trace":"deep"}));
        let PluginCommand::RunAction(mut decoded, context) = decode_command(wire).unwrap() else {
            panic!("expected RunAction")
        };
        let mut wrappers = 0;
        while let Action::SkipConfirm { action } = decoded {
            wrappers += 1;
            decoded = *action;
        }
        assert_eq!(wrappers, 70);
        assert_eq!(decoded, action);
        assert_eq!(context["trace"], "deep");
    });
}

#[test]
fn timeout_requires_finite_seconds_and_preserves_service_inputs() {
    let timeout = |seconds| PluginCommand::SetTimeout(FractionalSeconds::new(seconds));
    for seconds in [0.5, -1.0, f64::MAX] {
        assert_eq!(round_trip(timeout(seconds)), json!({"SetTimeout":seconds}));
    }
    for seconds in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            encode_command(timeout(seconds)).unwrap_err().to_string(),
            "SetTimeout: expected finite seconds"
        );
    }
}

fn direct(slot: usize, len: usize) {
    let (template, path) = fixtures::direct_fixture(slot);
    check_bytes(template, path, true, len, fixtures::direct_bytes);
}

fn action(container: usize, leaf: usize, wrapped: bool, len: usize) {
    let (mut action, suffix) = fixtures::action_fixture(leaf);
    if wrapped {
        action = fixtures::wrapped(fixtures::wrapped(action));
    }
    let (template, root) = fixtures::action_container(container, action);
    let wrappers = if wrapped {
        "/SkipConfirm/action/SkipConfirm/action"
    } else {
        ""
    };
    check_bytes(
        template,
        &format!("{root}{wrappers}{suffix}"),
        container == 0,
        len,
        fixtures::action_bytes,
    );
}

#[test]
fn direct_and_action_bytes_are_shaped_for_empty_and_non_utf8_payloads() {
    for len in [0, SMALL] {
        for slot in 0..4 {
            direct(slot, len);
        }
        for container in 0..3 {
            for leaf in 0..9 {
                for wrapped in [false, true] {
                    action(container, leaf, wrapped, len);
                }
            }
        }
    }
}

mod large_direct {
    use super::*;

    #[test]
    fn write() {
        direct(0, MAX_BYTES);
    }
    #[test]
    fn write_to_pane_id() {
        direct(1, MAX_BYTES);
    }
    #[test]
    fn web_request() {
        direct(2, MAX_BYTES);
    }
    #[test]
    fn fs_write() {
        direct(3, MAX_BYTES);
    }
}

macro_rules! action_tests {
    ($module:ident, $container:literal, $($name:ident: $leaf:literal, $wrapped:literal);+ $(;)?) => {
        mod $module {
            use super::*;
            $(
                #[test]
                fn $name() {
                    action($container, $leaf, $wrapped, MAX_BYTES);
                }
            )+
        }
    };
}

action_tests!(large_run_action, 0,
    write: 0, false; write_wrapped: 0, true;
    write_to_pane_id: 1, false; write_to_pane_id_wrapped: 1, true;
    pane_name_input: 2, false; pane_name_input_wrapped: 2, true;
    tab_name_input: 3, false; tab_name_input_wrapped: 3, true;
    search_input: 4, false; search_input_wrapped: 4, true;
    rename_terminal: 5, false; rename_terminal_wrapped: 5, true;
    rename_plugin: 6, false; rename_plugin_wrapped: 6, true;
    rename_tab: 7, false; rename_tab_wrapped: 7, true;
    rename_pane: 8, false; rename_pane_wrapped: 8, true;
);

macro_rules! legacy_action_tests {
    ($module:ident, $container:literal, $wrapped:literal) => {
        action_tests!($module, $container,
            write: 0, $wrapped; write_to_pane_id: 1, $wrapped; pane_name_input: 2, $wrapped;
            tab_name_input: 3, $wrapped; search_input: 4, $wrapped; rename_terminal: 5, $wrapped;
            rename_plugin: 6, $wrapped; rename_tab: 7, $wrapped; rename_pane: 8, $wrapped;
        );
    };
}

legacy_action_tests!(large_rebind_plain, 1, false);
legacy_action_tests!(large_rebind_wrapped, 1, true);
legacy_action_tests!(large_menu_plain, 2, false);
legacy_action_tests!(large_menu_wrapped, 2, true);

#[test]
fn large_rebind_legacy_array_above_marker_cap() {
    action(1, 4, false, MAX_BYTES + 1);
}

#[test]
fn large_menu_legacy_array_above_marker_cap() {
    action(2, 8, true, MAX_BYTES + 1);
}

fn definition(attrs: Vec<AttrDef>) -> PluginCommand {
    PluginCommand::DataDefineEntity {
        namespace: Some("shared:demo".into()),
        def: EntityDef::new("blobs", 7).attrs(attrs),
        allow_destructive: false,
    }
}

fn blob_default(len: usize) {
    let template = serde_json::to_value(definition(vec![
        AttrDef::int("ordinary").default(17i64),
        AttrDef::blob("body")
            .indexed()
            .default(DataValue::Blob(vec![])),
    ]))
    .unwrap();
    check_bytes(
        template,
        "/DataDefineEntity/def/attrs/1/default/Blob",
        true,
        len,
        fixtures::default_bytes,
    );
}

#[test]
fn large_blob_default_at_limit() {
    blob_default(MAX_BYTES);
}

fn apply(mutations: Vec<Mutation>) -> PluginCommand {
    PluginCommand::DataApply {
        namespace: Some("shared:demo".into()),
        mutations,
    }
}

fn blob_mutation_value(kind: &str, len: usize) {
    check_bytes(
        fixtures::mutation_fixture(kind, json!({"Eq":["older",{"Blob":[17]}]})),
        &format!("/DataApply/mutations/1/{kind}/values/1/1/Blob"),
        true,
        len,
        fixtures::mutation_value_bytes,
    );
}

mod large_blob_values {
    use super::*;

    #[test]
    fn put() {
        blob_mutation_value("Put", MAX_BYTES);
    }
    #[test]
    fn update() {
        blob_mutation_value("Update", MAX_BYTES);
    }
}

#[test]
fn large_blob_siblings_exceed_cap_in_total() {
    let command = apply(vec![Mutation::Put {
        entity: "blobs".into(),
        uid: Some("chosen".into()),
        values: vec![
            ("exact".into(), DataValue::Blob(bytes(MAX_BYTES))),
            ("sibling".into(), DataValue::Blob(vec![17])),
        ],
        expect_rev: Some(yinz_types::internal_ids::DataRevision::new(7)),
    }]);
    let wire = encode_command(command).unwrap();
    let put = &wire["DataApply"]["mutations"][0]["Put"];
    assert_eq!(put["entity"], "blobs");
    assert_eq!(put["uid"], "chosen");
    assert_eq!(put["expect_rev"], 7);
    assert_eq!(put["values"][0][0], "exact");
    assert_compact(&put["values"][0][1]["Blob"], MAX_BYTES);
    assert_eq!(
        put["values"][1],
        json!(["sibling", {"Blob":{"$yinz-bytes":"EQ=="}}])
    );
    let PluginCommand::DataApply {
        namespace,
        mutations,
    } = decode_command(wire).unwrap()
    else {
        panic!("expected DataApply")
    };
    assert_eq!(namespace.as_deref(), Some("shared:demo"));
    let [Mutation::Put {
        entity,
        uid,
        values,
        expect_rev,
    }] = mutations.as_slice()
    else {
        panic!("expected one Put")
    };
    assert_eq!(entity, "blobs");
    assert_eq!(uid.as_deref(), Some("chosen"));
    assert_eq!(
        *expect_rev,
        Some(yinz_types::internal_ids::DataRevision::new(7))
    );
    let [(exact, DataValue::Blob(actual)), (sibling, DataValue::Blob(other))] = values.as_slice()
    else {
        panic!("expected two Blobs")
    };
    assert_eq!(exact, "exact");
    assert_bytes(actual, MAX_BYTES);
    assert_eq!(sibling, "sibling");
    assert_eq!(other, &[17]);
}

fn request_predicate(kind: &str, op: &str, nested: bool, len: usize) {
    let (pred, tail) = fixtures::predicate(op, nested);
    let (template, root) = fixtures::request_fixture(kind, false, pred);
    check_bytes(
        template,
        &format!("{root}{tail}"),
        true,
        len,
        fixtures::request_bytes,
    );
}

fn mutation_predicate(kind: &str, op: &str, nested: bool, len: usize) {
    let (pred, tail) = fixtures::predicate(op, nested);
    check_bytes(
        fixtures::mutation_fixture(kind, pred),
        &format!("/DataApply/mutations/1/{kind}/filter{tail}"),
        nested || kind != "Update" || op == "In",
        len,
        fixtures::mutation_filter_bytes,
    );
}

macro_rules! predicate_tests {
    ($module:ident, $check:ident, $kind:literal, $($name:ident: $op:literal, $nested:literal);+ $(;)?) => {
        mod $module {
            use super::*;
            $(
                #[test]
                fn $name() {
                    $check($kind, $op, $nested, MAX_BYTES);
                }
            )+
        }
    };
}

macro_rules! root_and_nested_tests {
    ($module:ident, $check:ident, $kind:literal) => {
        predicate_tests!($module, $check, $kind,
            eq: "Eq", false; eq_nested: "Eq", true;
            ne: "Ne", false; ne_nested: "Ne", true;
            gt: "Gt", false; gt_nested: "Gt", true;
            gte: "Gte", false; gte_nested: "Gte", true;
            lt: "Lt", false; lt_nested: "Lt", true;
            lte: "Lte", false; lte_nested: "Lte", true;
            in_list: "In", false; in_list_nested: "In", true;
        );
    }
}

root_and_nested_tests!(large_blob_fetch, request_predicate, "DataFetch");
root_and_nested_tests!(large_blob_count, request_predicate, "DataCount");
root_and_nested_tests!(large_blob_watch, request_predicate, "DataWatch");
root_and_nested_tests!(large_blob_delete, mutation_predicate, "Delete");
root_and_nested_tests!(large_blob_assert_rows, mutation_predicate, "AssertRows");

macro_rules! update_predicate_tests {
    ($module:ident, $nested:literal) => {
        predicate_tests!($module, mutation_predicate, "Update",
            eq: "Eq", $nested; ne: "Ne", $nested; gt: "Gt", $nested; gte: "Gte", $nested;
            lt: "Lt", $nested; lte: "Lte", $nested; in_list: "In", $nested;
        );
    };
}

update_predicate_tests!(large_blob_update_root, false);
update_predicate_tests!(large_blob_update_nested, true);

#[test]
fn typed_blobs_use_the_expected_shapes_for_empty_and_non_utf8_payloads() {
    for len in [0, SMALL] {
        blob_default(len);
        for kind in ["Put", "Update"] {
            blob_mutation_value(kind, len);
        }
        for op in ["Eq", "Ne", "Gt", "Gte", "Lt", "Lte", "In"] {
            for nested in [false, true] {
                for kind in ["DataFetch", "DataCount", "DataWatch"] {
                    request_predicate(kind, op, nested, len);
                }
                for kind in ["Update", "Delete", "AssertRows"] {
                    mutation_predicate(kind, op, nested, len);
                }
            }
        }
    }
}

mod large_oversize {
    use super::*;

    #[test]
    fn write() {
        let error = encode_command(PluginCommand::Write(bytes(MAX_BYTES + 1))).unwrap_err();
        assert_eq!(error.to_string(), "encode Write bytes");
        assert!(format!("{error:#}").contains("binary payload exceeds 64 MiB"));
    }

    #[test]
    fn nested_run_action() {
        let command = PluginCommand::RunAction(
            wrap(
                Action::SearchInput {
                    input: bytes(MAX_BYTES + 1),
                },
                2,
            ),
            Default::default(),
        );
        let error = encode_command(command).unwrap_err();
        assert_eq!(error.to_string(), "encode RunAction bytes");
        assert!(format!("{error:#}").contains("binary payload exceeds 64 MiB"));
    }

    #[test]
    fn legacy_update_blob_rejected_before_projection() {
        let update = |len| {
            apply(vec![Mutation::Update {
                entity: "blobs".into(),
                filter: Pred::eq("body", DataValue::Blob(vec![17; len])),
                values: vec![],
                expect_rev: None,
            }])
        };
        REJECT_PROJECTION.set(true);
        let control = encode_command(update(1));
        let oversized = encode_command(update(MAX_BYTES + 1));
        REJECT_PROJECTION.set(false);
        assert_eq!(
            control.unwrap_err().to_string(),
            "command reached the JSON projection"
        );
        assert_eq!(
            oversized.unwrap_err().to_string(),
            "DataApply.mutations[0].Update.filter.Eq[1].Blob: binary payload exceeds 64 MiB"
        );
    }
}

#[test]
fn blob_defaults_keep_outer_indices() {
    let wire = round_trip(definition(vec![
        AttrDef::int("ordinary").default(17i64),
        AttrDef::blob("first").default(DataValue::Blob(vec![128])),
        AttrDef::blob("second")
            .required()
            .default(DataValue::Blob(vec![255])),
    ]));
    let attrs = &wire["DataDefineEntity"]["def"]["attrs"];
    assert_eq!(attrs[0]["default"], json!({"Int":17}));
    assert_eq!(attrs[1]["name"], "first");
    assert_eq!(attrs[1]["default"]["Blob"], json!({"$yinz-bytes":"gA=="}));
    assert_eq!(attrs[2]["name"], "second");
    assert_eq!(attrs[2]["required"], true);
    assert_eq!(attrs[2]["default"]["Blob"], json!({"$yinz-bytes":"/w=="}));
}

#[test]
fn blob_mutations_keep_outer_indices() {
    use yinz_types::internal_ids::DataRevision;

    let values = |byte| {
        vec![
            ("kind".into(), DataValue::Text("ordinary".into())),
            ("body".into(), DataValue::Blob(vec![byte])),
        ]
    };
    let wire = round_trip(apply(vec![
        Mutation::delete("other", Pred::IsNull("other".into())),
        Mutation::Put {
            entity: "blobs".into(),
            uid: Some("chosen".into()),
            values: values(128),
            expect_rev: Some(DataRevision::new(5)),
        },
        Mutation::Update {
            entity: "blobs".into(),
            filter: Pred::eq("older", DataValue::Blob(vec![17])),
            values: values(255),
            expect_rev: Some(DataRevision::new(7)),
        },
    ]));
    let mutations = &wire["DataApply"]["mutations"];
    assert_eq!(
        mutations[0],
        json!({"Delete":{"entity":"other","filter":{"IsNull":"other"}}})
    );
    let put = &mutations[1]["Put"];
    assert_eq!(put["uid"], "chosen");
    assert_eq!(put["expect_rev"], 5);
    assert_eq!(
        put["values"],
        json!([
            ["kind",{"Text":"ordinary"}],["body",{"Blob":{"$yinz-bytes":"gA=="}}]
        ])
    );
    let update = &mutations[2]["Update"];
    assert_eq!(update["expect_rev"], 7);
    assert_eq!(update["filter"], json!({"Eq":["older",{"Blob":[17]}]}));
    assert_eq!(
        update["values"],
        json!([
            ["kind",{"Text":"ordinary"}],["body",{"Blob":{"$yinz-bytes":"/w=="}}]
        ])
    );
}

#[test]
fn blob_predicate_branches_keep_distinct_markers() {
    let filter = Pred::And(vec![
        Pred::IsNull("first".into()),
        Pred::eq("body", DataValue::Blob(vec![0])),
        Pred::Or(vec![
            Pred::NotNull("second".into()),
            Pred::Not(Box::new(Pred::ne("body", DataValue::Blob(vec![17])))),
            Pred::In(
                "body".into(),
                vec![
                    DataValue::Text("ordinary".into()),
                    DataValue::Blob(vec![128]),
                    DataValue::Blob(vec![255]),
                ],
            ),
        ]),
    ]);
    let wire = round_trip(PluginCommand::DataFetch {
        request: FetchRequest::entity("blobs").filter(filter),
    });
    let request = &wire["DataFetch"]["request"];
    assert_eq!(request["entity"], "blobs");
    assert_eq!(
        request["filter"],
        json!({"And":[
            {"IsNull":"first"},
            {"Eq":["body",{"Blob":{"$yinz-bytes":"AA=="}}]},
            {"Or":[
                {"NotNull":"second"},
                {"Not":{"Ne":["body",{"Blob":{"$yinz-bytes":"EQ=="}}]}},
                {"In":["body",[
                    {"Text":"ordinary"},
                    {"Blob":{"$yinz-bytes":"gA=="}},
                    {"Blob":{"$yinz-bytes":"/w=="}}
                ]]}
            ]}
        ]})
    );
}

#[test]
fn nonfinite_reals_fail_at_typed_paths_with_finite_controls() {
    fn nested(real: f64) -> Pred {
        Pred::And(vec![Pred::Or(vec![Pred::Not(Box::new(Pred::In(
            "body".into(),
            vec![DataValue::Int(1), DataValue::Real(real)],
        )))])])
    }

    fn check(path: &str, pointer: &str, command: impl Fn(f64) -> PluginCommand) {
        let wire = round_trip(command(-0.25));
        assert_eq!(wire.pointer(pointer).unwrap(), &json!(-0.25));
        for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(
                encode_command(command(number)).unwrap_err().to_string(),
                format!("{path}.Real: expected a finite number")
            );
        }
    }

    check(
        "DataDefineEntity.def.attrs[1].default",
        "/DataDefineEntity/def/attrs/1/default/Real",
        |real| {
            definition(vec![
                AttrDef::int("ordinary"),
                AttrDef::real("body").default(real),
            ])
        },
    );
    check(
        "DataApply.mutations[0].Put.values[1][1]",
        "/DataApply/mutations/0/Put/values/1/1/Real",
        |real| {
            apply(vec![Mutation::Put {
                entity: "blobs".into(),
                uid: None,
                expect_rev: None,
                values: vec![
                    ("other".into(), DataValue::Int(1)),
                    ("body".into(), DataValue::Real(real)),
                ],
            }])
        },
    );
    check(
        "DataApply.mutations[0].Update.values[0][1]",
        "/DataApply/mutations/0/Update/values/0/1/Real",
        |real| {
            apply(vec![Mutation::Update {
                entity: "blobs".into(),
                expect_rev: None,
                filter: Pred::IsNull("body".into()),
                values: vec![("body".into(), DataValue::Real(real))],
            }])
        },
    );
    check(
        "DataFetch.request.filter.And[0].Or[0].Not.In[1][1]",
        "/DataFetch/request/filter/And/0/Or/0/Not/In/1/1/Real",
        |real| PluginCommand::DataFetch {
            request: FetchRequest::entity("blobs").filter(nested(real)),
        },
    );
    check(
        "DataApply.mutations[0].Update.filter.Eq[1]",
        "/DataApply/mutations/0/Update/filter/Eq/1/Real",
        |real| {
            apply(vec![Mutation::Update {
                entity: "blobs".into(),
                expect_rev: None,
                filter: Pred::eq("body", DataValue::Real(real)),
                values: vec![],
            }])
        },
    );
    check(
        "DataApply.mutations[0].Delete.filter.And[0].Or[0].Not.In[1][1]",
        "/DataApply/mutations/0/Delete/filter/And/0/Or/0/Not/In/1/1/Real",
        |real| apply(vec![Mutation::delete("blobs", nested(real))]),
    );
}
