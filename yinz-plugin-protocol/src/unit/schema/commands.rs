use super::*;
use crate::{decode_command, encode_command, legacy_wire_tests as wire};
use yinz_types::{
    data::{CommandType, PluginCommand},
    units::FractionalSeconds,
};

static COMMAND: LazyLock<JSONSchema> = LazyLock::new(|| definition("PluginCommand"));

fn command(value: &Value, valid: bool) {
    check(&COMMAND, value, valid, "PluginCommand");
    let call = v1::RunnerMessage::HostCall(v1::HostCall {
        exchange_id: 4,
        actor: None,
        permission_id: None,
        command: value.clone(),
    });
    message(&json!(call), false, valid, "HostCall");
}

fn encode(native: PluginCommand) -> Value {
    let result = encode_command(native).unwrap();
    command(&result, true);
    result
}

#[test]
fn command_forms() {
    let mut count = 0;
    for kind in CommandType::iter() {
        let name = kind.to_string();
        let unit = DOCUMENT["definitions"]["PluginCommand"]["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| {
                b["const"] == name
                    || b["enum"]
                        .as_array()
                        .is_some_and(|a| a.contains(&json!(name)))
            });
        command(&json!(name), unit);
        if unit {
            count += 1;
            assert_eq!(encode(decode_command(json!(name)).unwrap()), json!(name));
        }
        let open = matches!(
            kind,
            CommandType::ValidateProjectMatch | CommandType::PublishProjectLocations
        );
        command(&json!({&name:{"unexpected":42}}), open);
        command(&json!({&name: null,"extra":true}), false);
    }
    assert_eq!(count, 61);
    for value in [
        json!("Unknown"),
        json!({"Unknown":null}),
        json!({MARKER:"%%%"}),
    ] {
        command(&value, false);
    }
}

fn slot(native: PluginCommand, path: &str, compact: bool, empty: bool) -> Value {
    let value = encode(native);
    let bytes = if empty {
        json!([])
    } else {
        json!([0, 128, 255])
    };
    let marker = json!({MARKER:if empty {""} else {"AID/"}});
    let (expected, swapped) = if compact {
        (marker, bytes)
    } else {
        (bytes, marker)
    };
    assert_eq!(value.pointer(path), Some(&expected), "{path}");
    command(&replace(&value, path, swapped), false);
    let invalid = if compact {
        [
            json!({MARKER:"AB=="}),
            json!({MARKER:"AA="}),
            json!({MARKER:"", "extra":true}),
        ]
    } else {
        [json!([256]), json!([-1]), json!([0.5])]
    };
    for bad in invalid {
        check(&COMMAND, &replace(&value, path, bad), false, path);
    }
    value
}

#[test]
fn command_byte_carriers() {
    for bytes in [vec![], vec![0, 128, 255]] {
        let empty = bytes.is_empty();
        let mut paths = BTreeSet::new();
        let mut exercise =
            |template: Value,
             path: &str,
             compact: bool,
             extract: fn(&mut PluginCommand) -> &mut Vec<u8>| {
                let mut native = decode_command(template).unwrap();
                *extract(&mut native) = bytes.clone();
                assert!(paths.insert(path.to_string()), "{path}");
                slot(native, path, compact, empty)
            };
        for i in 0..4 {
            let (template, path) = wire::direct_fixture(i);
            exercise(template, path, true, wire::direct_bytes);
        }
        for i in [0, 1, 2, 4, 5, 6] {
            for leaf in 0..9 {
                for wrapped in [false, true] {
                    let (mut action, tail) = wire::action_fixture(leaf);
                    let prefix = if wrapped {
                        action = wire::wrapped(wire::wrapped(action));
                        "/SkipConfirm/action/SkipConfirm/action"
                    } else {
                        ""
                    };
                    let (template, root) = wire::action_container(i, action);
                    let result = exercise(
                        template,
                        &format!("{root}{prefix}{tail}"),
                        i == 0,
                        wire::action_bytes,
                    );
                    if i == 2 {
                        assert!(result["SetContextMenu"]["items"][2]
                            .get("actions")
                            .is_none());
                        command(
                            &replace(&result, "/SetContextMenu/items/1/actions", json!([])),
                            false,
                        );
                    }
                }
            }
        }
        exercise(
            wire::default_fixture(true, true).0,
            "/DataDefineEntity/def/attrs/1/default/Blob",
            true,
            wire::default_bytes,
        );
        for kind in ["Put", "Update"] {
            let template = wire::mutation_fixture(kind, json!({"Eq":["body",{"Blob":[42]}]}));
            let value = exercise(
                template,
                &format!("/DataApply/mutations/1/{kind}/values/1/1/Blob"),
                true,
                wire::mutation_value_bytes,
            );
            if kind == "Update" {
                assert_eq!(
                    value["DataApply"]["mutations"][1]["Update"]["filter"]["Eq"][1]["Blob"],
                    json!([42])
                );
            }
        }
        for op in ["Eq", "Ne", "Gt", "Gte", "Lt", "Lte", "In"] {
            for nested in [false, true] {
                let (pred, tail) = wire::predicate(op, nested);
                for tag in ["DataFetch", "DataCount", "DataWatch"] {
                    let (template, root) = wire::request_fixture(tag, false, pred.clone());
                    exercise(
                        template,
                        &format!("{root}{tail}"),
                        true,
                        wire::request_bytes,
                    );
                }
                for tag in ["Update", "Delete", "AssertRows"] {
                    exercise(
                        wire::mutation_fixture(tag, pred.clone()),
                        &format!("/DataApply/mutations/1/{tag}/filter{tail}"),
                        tag != "Update" || nested || op == "In",
                        wire::mutation_filter_bytes,
                    );
                }
            }
        }
        assert_eq!(paths.len(), 4 + 6 * 9 * 2 + 1 + 2 + 7 * 2 * 6);
        let tags = paths
            .iter()
            .map(|s| s.split('/').nth(1).unwrap())
            .collect::<BTreeSet<_>>();
        assert_eq!(
            tags,
            BTreeSet::from([
                "Write",
                "WriteToPaneId",
                "FsWrite",
                "WebRequest",
                "RunAction",
                "RebindKeys",
                "RebindKeysGuarded",
                "SetInputLayer",
                "SetContextMenu",
                "DataDefineEntity",
                "DataApply",
                "DataFetch",
                "DataCount",
                "DataWatch"
            ])
        );
    }
}

#[test]
fn command_boundaries() {
    for value in [
        Value::Null,
        json!([1]),
        json!(false),
        json!(17),
        json!({MARKER:"%%%"}),
    ] {
        for sample in [
            json!({"PublishProjectLocations":value}),
            json!({"ValidateProjectMatch":value}),
            json!({"SetPaneMetadata":[{"Plugin":7},"key",value]}),
            json!({"EditConfiguration":{"revision":"a","destination":"session","reset":[],"patches":[{"reset":false,"path":["x"],"node":{"name":"x","arguments":[value],"properties":{"k":value},"children":[]}}]}}),
        ] {
            assert_eq!(encode(decode_command(sample.clone()).unwrap()), sample);
        }
    }
    for sample in [
        json!({"SetTimeout":-1.5}),
        json!({"EditConfiguration":{"revision":"a","destination":"permanent","reset":[["x"]],"patches":[],"preview":true}}),
        json!({"GetClientTimezone":{"client_id":12}}),
        json!({"SetTabProjects":{"0":"a","10":"b"}}),
        json!({"RequestPluginPermissions":["AuthorPlugins"]}),
        json!({"Subscribe":["ProjectProvidersChanged"]}),
        json!({"Pick":{"Attach":{"pane_id":{"Terminal":8}}}}),
        json!({"CommandPalette":{"type":"register","id":"a","registration":"r","staticActions":false,"title":"a"}}),
        json!({"SwitchSession":{"name":null,"cwd":null,"layout":null,"tab_position":null,"pane_id":[3,true]}}),
        json!({"SetProjectContext":[["a"],[[{"Terminal":7},"a"]],{}]}),
        json!({"RunCommand":[["x"],{},"/",{},null,false]}),
        json!({"ResolveNotification":{"id":7,"decision":"Pass"}}),
        json!({"HttpPublish":{"path":"/","content_type":"text/plain","body":"x"}}),
        json!({"HttpSection":{"id":"lab","label":"Lab","module":"main.js","directory":"web"}}),
        json!({"HttpAgentCard":{"id":"issue","section":"lab","key":"swamp.issue","inspector_label":"Lab",
            "label":[{"prefix":"#","field":"id"}],"badge":true,"link":{"page":"issues","field":"id"}}}),
        json!({"HttpAgentCard":{"id":"issue","section":"lab","key":"swamp.issue",
            "label":[{"prefix":"#","field":"id"}],"badge":true,"link":{"page":"issues","field":"id"}}}),
    ] {
        assert_eq!(encode(decode_command(sample.clone()).unwrap()), sample);
    }
    for input in [
        json!({"FsWrite":{"path":"a","contents":"text","append":false,"create_dirs":false}}),
        json!({"Write":[255]}),
        json!({"FsRead":{"path":"/","max_bytes":null}}),
        json!({"FsMetadata":{"path":"/"}}),
        json!({"OpenCommandPane":[{"path":"x","remote_host":"example"},{}]}),
        json!({"SpawnAgent":{"spec":{}}}),
        wire::request_fixture("DataFetch", true, json!({"IsNull":"x"})).0,
        wire::default_fixture(true, true).0,
    ] {
        command(&input, false);
        let native = decode_command(input.clone()).unwrap_or_else(|e| panic!("{input}: {e:#}"));
        let canonical = encode(native);
        assert_ne!(input, canonical);
        assert_eq!(
            encode(decode_command(canonical.clone()).unwrap()),
            canonical
        );
    }
    for sample in [
        json!({"GetClientTimezone":{"client_id":null}}),
        json!({"GetClientTimezone":{"client_id":4294967296u64}}),
        json!({"GetLocalUtcOffset":{"epoch_ms":0,"timezone":null}}),
        json!({"SetTabProjects":{"01":"a"}}),
        json!({"SetTabProjects":{"-1":"a"}}),
        json!({"SetTabProjects":{"18446744073709551616":"a"}}),
        json!({"Subscribe":["Timer","Timer"]}),
        json!({"Unsubscribe":["Unknown"]}),
        json!({"RequestPluginPermissions":["Unknown"]}),
        json!({"Pick":{"Attach":{"pane_id":8}}}),
        json!({"SwitchSession":{"name":null,"cwd":null,"layout":null,"tab_position":null,"pane_id":{"Terminal":8}}}),
        json!({"RunCommand":[["x"],{},"/",{},null]}),
        json!({"SetProjectContext":[[],[]]}),
        json!({"SetTimeout":null}),
        json!({"HttpSection":{"id":"lab","label":"Lab","module":"main.js"}}),
        json!({"HttpAgentCard":{"id":"issue","section":"lab","key":"swamp.issue","label":"html"}}),
        json!({"GetHttpSections":{}}),
        json!({"SetPaneMetadata":[7,"key",null]}),
        json!({"CommandPalette":{"type":"register","id":"a","registration":"r","static_actions":false,"title":"a"}}),
    ] {
        command(&sample, false);
    }
    assert!(
        encode_command(PluginCommand::SetTimeout(FractionalSeconds::new(
            f64::INFINITY
        )))
        .is_err()
    );
    let (template, root) =
        wire::request_fixture("DataCount", false, json!({"Eq":["n",{"Real":1.0}]}));
    let mut native = decode_command(template).unwrap();
    let value = encode(native.clone());
    command(
        &replace(&value, &format!("{root}/Eq/1/Real"), Value::Null),
        false,
    );
    let PluginCommand::DataCount { request } = &mut native else {
        unreachable!()
    };
    request.filter = Some(yinz_types::plugin_data::Pred::Eq(
        "n".into(),
        DataValue::Real(f64::NAN),
    ));
    assert!(encode_command(native).is_err());
}

/// Hosts older than the flag reject it, so an ordinary action must not carry it.
#[test]
fn palette_action_status_and_resolved_error_are_omitted_unless_set() {
    let reply = |action: Value| {
        json!({"CommandPalette":{
            "type":"reply",
            "scope":{"registration":"r","opening":1,"view":2,"revision":3},
            "result":{"Ok":{"type":"actions","actions":[action]}},
        }})
    };
    let action = |extra: Value| {
        let mut action = json!({"id":"a","label":"A","description":"","aliases":[],"handle":"h"});
        let fields = action.as_object_mut().unwrap();
        fields.extend(extra.as_object().unwrap().clone());
        action
    };
    let plain = reply(action(json!({})));
    assert_eq!(encode(decode_command(plain.clone()).unwrap()), plain);
    let status = reply(action(json!({"status":true})));
    assert_eq!(encode(decode_command(status.clone()).unwrap()), status);
    let explicit = reply(action(json!({"status":false})));
    command(&explicit, true);
    assert_eq!(encode(decode_command(explicit).unwrap()), plain);
    command(&reply(action(json!({"status":"yes"}))), false);
    for resolves in [
        json!({"error":"old"}),
        json!({"error":"old","replacement":"new"}),
    ] {
        let resolving = reply(action(json!({ "resolves": resolves })));
        command(&resolving, true);
        assert_eq!(
            encode(decode_command(resolving.clone()).unwrap()),
            resolving
        );
    }
    for resolves in [json!("old"), json!({"replacement":"new"})] {
        command(&reply(action(json!({ "resolves": resolves }))), false);
    }
}

#[test]
fn reply_to_call_accepts_exactly_one_text_or_reason() {
    for result in [json!({"Ok":"opened"}), json!({"Err":"no such request"})] {
        let value = json!({"ReplyToCall":{"call":"7","result":result}});
        assert_eq!(encode(decode_command(value.clone()).unwrap()), value);
    }
    for fields in [
        json!({"call":"7"}),
        json!({"call":7,"result":{"Ok":"opened"}}),
        json!({"call":"7","result":{"Ok":null}}),
        json!({"call":"7","result":"opened"}),
    ] {
        command(&json!({ "ReplyToCall": fields }), false);
    }
}

#[test]
fn arrange_panes_wire_shape() {
    use yinz_types::data::{PaneId, PaneTree};
    use yinz_types::internal_ids::{PluginId, TerminalId};

    let terminal = |id| PaneTree::Pane(PaneId::Terminal(TerminalId::new(id)));
    let row = PaneTree::Row(vec![(2, terminal(1)), (1, terminal(2))]);
    let nested = PaneTree::Column(vec![
        (1, row.clone()),
        (
            u32::MAX,
            PaneTree::Row(vec![
                (1, PaneTree::Pane(PaneId::Plugin(PluginId::new(3)))),
                (
                    3,
                    PaneTree::Column(vec![(1, terminal(4)), (1, terminal(5))]),
                ),
            ]),
        ),
    ]);
    for (tree, wire) in [
        (
            row,
            json!({"ArrangePanes":{"Row":[[2,{"Pane":{"Terminal":1}}],[1,{"Pane":{"Terminal":2}}]]}}),
        ),
        (terminal(1), json!({"ArrangePanes":{"Pane":{"Terminal":1}}})),
        (
            PaneTree::Stack(vec![PaneId::Terminal(TerminalId::new(1))]),
            json!({"ArrangePanes":{"Stack":[{"Terminal":1}]}}),
        ),
        (
            PaneTree::Column(vec![
                (
                    1,
                    PaneTree::Stack(vec![
                        PaneId::Terminal(TerminalId::new(2)),
                        PaneId::Plugin(PluginId::new(3)),
                    ]),
                ),
                (2, terminal(1)),
            ]),
            json!({"ArrangePanes":{"Column":[
                [1,{"Stack":[{"Terminal":2},{"Plugin":3}]}],
                [2,{"Pane":{"Terminal":1}}]
            ]}}),
        ),
        (
            nested,
            json!({"ArrangePanes":{"Column":[
                [1,{"Row":[[2,{"Pane":{"Terminal":1}}],[1,{"Pane":{"Terminal":2}}]]}],
                [4294967295_u32,{"Row":[
                    [1,{"Pane":{"Plugin":3}}],
                    [3,{"Column":[[1,{"Pane":{"Terminal":4}}],[1,{"Pane":{"Terminal":5}}]]}]
                ]}]
            ]}}),
        ),
    ] {
        let native = PluginCommand::ArrangePanes(tree);
        assert_eq!(encode(native.clone()), wire);
        assert_eq!(decode_command(wire).unwrap(), native);
    }
    for tree in [
        json!(null),
        json!([]),
        json!("Row"),
        json!({"Stack":[[1,{"Pane":{"Terminal":1}}]]}),
        json!({"Stack":[[1,{"Terminal":1}]]}),
        json!({"Stack":[{"Pane":{"Terminal":1}}]}),
        json!({"Stack":{"Terminal":1}}),
        json!({"Stack":[1]}),
        json!({"Stack":null}),
        json!({"Pane":1}),
        json!({"Row":{"Pane":{"Terminal":1}}}),
        json!({"Row":[{"Pane":{"Terminal":1}}]}),
        json!({"Row":[[1]]}),
        json!({"Row":[[-1,{"Pane":{"Terminal":1}}]]}),
        json!({"Row":[[1.5,{"Pane":{"Terminal":1}}]]}),
        json!({"Column":[[1,{"Row":[[1,{"Pane":"Terminal"}]]}]]}),
    ] {
        let wire = json!({"ArrangePanes":tree});
        command(&wire, false);
        assert!(decode_command(wire.clone()).is_err(), "{wire}");
    }
}

#[test]
fn call_command_takes_an_id_a_name_and_optional_text() {
    for value in [
        json!({"CallCommand":{"id":"a","name":"pr.open"}}),
        json!({"CallCommand":{"id":"a","name":"pr.open","payload":"7"}}),
    ] {
        assert_eq!(encode(decode_command(value.clone()).unwrap()), value);
    }
    let null = json!({"CallCommand":{"id":"a","name":"pr.open","payload":null}});
    command(&null, true);
    for fields in [
        json!({"name":"pr.open"}),
        json!({"id":"a"}),
        json!({"id":1,"name":"pr.open"}),
        json!({"id":"a","name":"pr.open","payload":{"number":7}}),
    ] {
        command(&json!({ "CallCommand": fields }), false);
    }
}

#[test]
fn status_segment_wire() {
    use yinz_types::data::{StatusSegmentView, StatusStyle};
    let put = json!({"PutStatusSegment":{
        "id":"jobs","audience":"All","target":{"Tab":7},"priority":-1,
        "text":"Ready","style":"Emphasis","actionable":true
    }});
    for wire in [
        put.clone(),
        json!({"RemoveStatusSegment":"jobs"}),
        json!({"ActivateStatusSegment":"token"}),
    ] {
        assert_eq!(encode(decode_command(wire.clone()).unwrap()), wire);
    }
    command(
        &replace(&put, "/PutStatusSegment/priority", json!("1")),
        false,
    );
    let view = roundtrip(&Event::StatusSegments(vec![StatusSegmentView {
        text: "Ready".into(),
        style: StatusStyle::Emphasis,
        handle: Some("token".into()),
    }]));
    assert_eq!(
        view,
        json!({"StatusSegments":[{"text":"Ready","style":"Emphasis","handle":"token"}]})
    );
    assert_eq!(
        roundtrip(&Event::StatusSegmentActivated("jobs".into())),
        json!({"StatusSegmentActivated":"jobs"})
    );
}

#[test]
fn context_menu_publisher_wire() {
    let put = json!({"PutContextMenuEntry":{
        "id":"copy_url","label":"Share","audience":"Actor","priority":2,
        "pane_type":"Terminal","has_selection":true
    }});
    for wire in [put.clone(), json!({"RemoveContextMenuEntry":"copy_url"})] {
        assert_eq!(encode(decode_command(wire.clone()).unwrap()), wire);
    }
    for bad in [
        replace(&put, "/PutContextMenuEntry/pane_type", json!("Shell")),
        replace(&put, "/PutContextMenuEntry/has_selection", json!("yes")),
        insert(&put, "/PutContextMenuEntry/actions", json!(["Quit"])),
    ] {
        command(&bad, false);
        assert!(decode_command(bad).is_err());
    }
    assert_eq!(
        roundtrip(&Event::ContextMenuEntryActivated("copy_url".into())),
        json!({"ContextMenuEntryActivated":"copy_url"})
    );
}
