use crate::{decode_command, positions_tests::assert_path};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use yinz_types::{
    data::PluginCommand,
    input::actions::Action,
    plugin_data::{DataValue, Mutation, Pred},
};

const LIMIT: usize = 67_108_864;
const SMALL: &[u8] = &[0, 128, 255];

fn pattern(size: usize) -> Vec<u8> {
    let mut bytes = SMALL.repeat(size.div_ceil(SMALL.len()));
    bytes.truncate(size);
    bytes
}

fn marker(bytes: &[u8]) -> Value {
    json!({"$yinz-bytes":STANDARD.encode(bytes)})
}

fn array(bytes: &[u8]) -> Value {
    let mut values = Vec::with_capacity(bytes.len());
    for &byte in bytes {
        values.push(Value::from(byte));
    }
    Value::Array(values)
}

// Each fixture names the leaf independently of the transport policy and uses ordinary
// serde on the empty-array template as the control for all surrounding metadata.
fn check(
    mut wire: Value,
    path: &str,
    compact: bool,
    bytes: &[u8],
    as_marker: bool,
    extract: impl FnOnce(&mut PluginCommand) -> &mut Vec<u8>,
) {
    assert_path(path, compact);
    let expected: PluginCommand = serde_json::from_value(wire.clone()).unwrap();
    *wire.pointer_mut(path).unwrap() = if as_marker {
        marker(bytes)
    } else {
        array(bytes)
    };
    let mut command = decode_command(wire).unwrap();
    let actual = std::mem::take(extract(&mut command));
    assert_eq!(actual.len(), bytes.len(), "{path}");
    assert!(actual == bytes, "payload differs at {path}");
    assert_eq!(command, expected);
}

pub(super) fn direct_bytes(command: &mut PluginCommand) -> &mut Vec<u8> {
    match command {
        PluginCommand::Write(bytes)
        | PluginCommand::WriteToPaneId(bytes, _)
        | PluginCommand::WebRequest(_, _, _, bytes, _, _, _)
        | PluginCommand::FsWrite {
            contents: bytes, ..
        } => bytes,
        _ => panic!("expected a direct command byte leaf"),
    }
}

pub(super) fn direct_fixture(slot: usize) -> (Value, &'static str) {
    match slot {
        0 => (json!({"Write":[]}), "/Write"),
        1 => (
            json!({"WriteToPaneId":[[],{"Terminal":5}]}),
            "/WriteToPaneId/0",
        ),
        2 => (
            json!({"WebRequest":[
                "https://example.invalid","Post",{"Header":"value"},[],
                {"trace":"web"},"stream","socks5://proxy.invalid:1080"
            ]}),
            "/WebRequest/3",
        ),
        3 => (
            json!({"FsWrite":{
                "path":"/data/out","contents":[],"append":true,"create_dirs":false
            }}),
            "/FsWrite/contents",
        ),
        _ => unreachable!(),
    }
}

pub(super) fn wrapped(action: Value) -> Value {
    json!({"SkipConfirm":{"action":action}})
}

pub(super) fn action_fixture(leaf: usize) -> (Value, &'static str) {
    match leaf {
        0 => (
            json!({"Write":{
                "bytes":[],"key_with_modifier":[{"Char":"p"},["Ctrl"]],
                "is_kitty_keyboard_protocol":true
            }}),
            "/Write/bytes",
        ),
        1 => (
            json!({"WriteToPaneId":{"bytes":[],"pane_id":{"Terminal":5}}}),
            "/WriteToPaneId/bytes",
        ),
        2 => (
            json!({"PaneNameInput":{"input":[]}}),
            "/PaneNameInput/input",
        ),
        3 => (json!({"TabNameInput":{"input":[]}}), "/TabNameInput/input"),
        4 => (json!({"SearchInput":{"input":[]}}), "/SearchInput/input"),
        5 => (
            json!({"RenameTerminalPane":{"pane_id":5,"name":[]}}),
            "/RenameTerminalPane/name",
        ),
        6 => (
            json!({"RenamePluginPane":{"pane_id":5,"name":[]}}),
            "/RenamePluginPane/name",
        ),
        7 => (
            json!({"RenameTab":{"tab_index":1,"name":[]}}),
            "/RenameTab/name",
        ),
        8 => (
            json!({"RenamePaneByPaneId":{"pane_id":{"Terminal":5},"name":[]}}),
            "/RenamePaneByPaneId/name",
        ),
        _ => unreachable!(),
    }
}

pub(super) fn action_container(container: usize, action: Value) -> (Value, &'static str) {
    match container {
        0 => (
            json!({"RunAction":[action,{"trace":"run"}]}),
            "/RunAction/0",
        ),
        1 => (
            json!({"RebindKeys":{
                "keys_to_rebind":[["Normal",[{"Char":"k"},["Alt"]],[
                    {"SearchInput":{"input":[42]}}, action
                ]]],"keys_to_unbind":[],"write_config_to_disk":false
            }}),
            "/RebindKeys/keys_to_rebind/0/2/1",
        ),
        2 => (
            json!({"SetContextMenu":{"request_id":13,"items":[
                [24,"positional",null,[{"SearchInput":{"input":[42]}}],{},false,true],
                {"id":23,"label":"named","shortcut":"N","actions":[action],
                 "context":{"item":"named"},"disabled":true,"separator":false},
                {"id":25,"label":"actionless"}
            ]}}),
            "/SetContextMenu/items/1/actions/0",
        ),
        3 => (
            json!({"SetContextMenu":{"request_id":13,"items":[
                {"id":23,"label":"named","actions":[{"SearchInput":{"input":[42]}}]},
                [24,"positional","P",[action],{"item":"positional"},false,true],
                {"id":25,"label":"actionless"}
            ]}}),
            "/SetContextMenu/items/1/3/0",
        ),
        4 => {
            let mut command = guarded_rebind();
            command["RebindKeysGuarded"]["keys_to_rebind"][0][2][1] = action;
            (command, "/RebindKeysGuarded/keys_to_rebind/0/2/1")
        },
        5 => {
            let mut command = guarded_rebind();
            command["RebindKeysGuarded"]["expected"]["keybinds"][0][1][0][1][1] = action;
            (command, "/RebindKeysGuarded/expected/keybinds/0/1/0/1/1")
        },
        6 => (
            json!({"SetInputLayer":{"layer":{"bindings":[
                {"keys":[[{"Char":"j"},[]]],"actions":[]},
                {"keys":[[{"Char":"k"},["Alt"]]],"actions":[
                    {"SearchInput":{"input":[42]}}, action
                ]}
            ],"swallow_unmatched":true}}}),
            "/SetInputLayer/layer/bindings/1/actions/1",
        ),
        _ => unreachable!(),
    }
}

/// Each action list holds one action besides the slot a container test fills.
fn guarded_rebind() -> Value {
    let actions = json!([{"SearchInput":{"input":[42]}}, "Quit"]);
    json!({"RebindKeysGuarded":{
        "keys_to_rebind":[["Normal",[{"Char":"k"},["Alt"]],actions]],
        "keys_to_unbind":[],"write_config_to_disk":false,
        "expected":{"session_name":"work","mode":"Normal","base_mode":"Normal","keybinds":[
            ["Normal",[[[{"Char":"k"},["Alt"]],actions]]]
        ]}
    }})
}

pub(super) fn action_bytes(command: &mut PluginCommand) -> &mut Vec<u8> {
    let mut action = match command {
        PluginCommand::RunAction(action, _) => action,
        PluginCommand::RebindKeys { keys_to_rebind, .. } => &mut keys_to_rebind[0].2[1],
        PluginCommand::SetContextMenu { items, .. } => &mut items[1].actions[0],
        PluginCommand::SetInputLayer { layer: Some(layer) } => &mut layer.bindings[1].actions[1],
        // Whichever list the container filled in.
        PluginCommand::RebindKeysGuarded {
            keys_to_rebind,
            expected,
            ..
        } => {
            if matches!(keys_to_rebind[0].2[1], Action::Quit) {
                &mut expected.keybinds[0].1[0].1[1]
            } else {
                &mut keys_to_rebind[0].2[1]
            }
        },
        _ => panic!("expected an Action container"),
    };
    while let Action::SkipConfirm { action: inner } = action {
        action = inner;
    }
    match action {
        Action::Write { bytes, .. } | Action::WriteToPaneId { bytes, .. } => bytes,
        Action::PaneNameInput { input }
        | Action::TabNameInput { input }
        | Action::SearchInput { input } => input,
        Action::RenameTerminalPane { name, .. }
        | Action::RenamePluginPane { name, .. }
        | Action::RenameTab { name, .. }
        | Action::RenamePaneByPaneId { name, .. } => name,
        _ => panic!("expected an Action byte leaf"),
    }
}

fn check_action(container: usize, leaf: usize, bytes: &[u8]) {
    for wrappers in [false, true] {
        let (mut action, path) = action_fixture(leaf);
        if wrappers {
            action = wrapped(wrapped(action));
        }
        let (wire, root) = action_container(container, action);
        let wrappers = if wrappers {
            "/SkipConfirm/action/SkipConfirm/action"
        } else {
            ""
        };
        let path = format!("{root}{wrappers}{path}");
        check(
            wire.clone(),
            &path,
            container == 0,
            bytes,
            false,
            action_bytes,
        );
        if container == 0 {
            check(wire, &path, true, bytes, true, action_bytes);
        }
    }
}

pub(super) fn default_fixture(positional_def: bool, positional_attr: bool) -> (Value, String) {
    let attr = if positional_attr {
        json!(["body","Blob",true,false,false,true,{"Blob":[]}])
    } else {
        json!({"name":"body","kind":"Blob","indexed":true,"full_text":false,
            "unique":false,"required":true,"default":{"Blob":[]}})
    };
    let sibling = json!({"name":"other","kind":"Blob","indexed":false,"full_text":false,
        "unique":false,"required":false,"default":{"Blob":[17]}});
    let def = if positional_def {
        json!(["blobs", 7, [sibling, attr]])
    } else {
        json!({"name":"blobs","version":7,"attrs":[sibling,attr]})
    };
    let attrs = if positional_def { "2" } else { "attrs" };
    let default = if positional_attr { "6" } else { "default" };
    (
        json!({"DataDefineEntity":{"namespace":"shared:demo","def":def,"allow_destructive":false}}),
        format!("/DataDefineEntity/def/{attrs}/1/{default}/Blob"),
    )
}

fn blob(value: &mut DataValue) -> &mut Vec<u8> {
    let DataValue::Blob(bytes) = value else {
        panic!("expected Blob")
    };
    bytes
}

pub(super) fn default_bytes(command: &mut PluginCommand) -> &mut Vec<u8> {
    let PluginCommand::DataDefineEntity { def, .. } = command else {
        panic!("expected definition")
    };
    blob(def.attrs[1].default.as_mut().unwrap())
}

fn comparison(operation: &str) -> (Value, String) {
    if operation == "In" {
        (
            json!({"In":["body",[{"Text":"ordinary"},{"Blob":[17]},{"Blob":[]}]]}),
            "/In/1/2/Blob".into(),
        )
    } else {
        (
            json!({operation:["body",{"Blob":[]}]}),
            format!("/{operation}/1/Blob"),
        )
    }
}

pub(super) fn predicate(operation: &str, nested: bool) -> (Value, String) {
    let (pred, path) = comparison(operation);
    if nested {
        (
            json!({"And":[{"IsNull":"other"},{"Or":[{"NotNull":"other"},{"Not":pred}]}]}),
            format!("/And/1/Or/1/Not{path}"),
        )
    } else {
        (pred, path)
    }
}

fn predicate_bytes(mut pred: &mut Pred) -> &mut Vec<u8> {
    loop {
        match pred {
            Pred::Eq(_, value)
            | Pred::Ne(_, value)
            | Pred::Gt(_, value)
            | Pred::Gte(_, value)
            | Pred::Lt(_, value)
            | Pred::Lte(_, value) => return blob(value),
            Pred::In(_, values) => return blob(&mut values[2]),
            Pred::And(items) | Pred::Or(items) => pred = &mut items[1],
            Pred::Not(inner) => pred = inner,
            _ => panic!("expected Blob predicate"),
        }
    }
}

pub(super) fn request_fixture(tag: &str, positional: bool, pred: Value) -> (Value, String) {
    let request = if positional {
        json!([
            "shared:demo",
            "blobs",
            pred,
            "find",
            [["body", "Desc"]],
            ["body"],
            19,
            2,
            8
        ])
    } else {
        json!({"namespace":"shared:demo","entity":"blobs","filter":pred,"search":"find",
            "sort":[["body","Desc"]],"select":["body"],"limit":19,"offset":2,"after_id":8})
    };
    let payload = if tag == "DataWatch" {
        json!({"request":request,"mode":"Ids"})
    } else {
        json!({"request":request})
    };
    let filter = if positional { "2" } else { "filter" };
    (json!({tag:payload}), format!("/{tag}/request/{filter}"))
}

pub(super) fn request_bytes(command: &mut PluginCommand) -> &mut Vec<u8> {
    let request = match command {
        PluginCommand::DataFetch { request }
        | PluginCommand::DataCount { request }
        | PluginCommand::DataWatch { request, .. } => request,
        _ => panic!("expected data request"),
    };
    predicate_bytes(request.filter.as_mut().unwrap())
}

pub(super) fn mutation_fixture(kind: &str, filter: Value) -> Value {
    let data = match kind {
        "Put" => {
            json!({"entity":"blobs","uid":"chosen","values":[["other",{"Blob":[17]}],["body",{"Blob":[]}]],"expect_rev":7})
        },
        "Update" => {
            json!({"entity":"blobs","filter":filter,"values":[["other",{"Blob":[17]}],["body",{"Blob":[]}]],"expect_rev":7})
        },
        "Delete" => json!({"entity":"blobs","filter":filter}),
        "AssertRows" => json!({"entity":"blobs","filter":filter,"rows":[[5,7]]}),
        _ => unreachable!(),
    };
    json!({"DataApply":{"namespace":"shared:demo","mutations":[
        {"Delete":{"entity":"other","filter":{"IsNull":"other"}}},{kind:data}
    ]}})
}

fn mutation(command: &mut PluginCommand) -> &mut Mutation {
    let PluginCommand::DataApply { mutations, .. } = command else {
        panic!("expected DataApply")
    };
    &mut mutations[1]
}

pub(super) fn mutation_value_bytes(command: &mut PluginCommand) -> &mut Vec<u8> {
    match mutation(command) {
        Mutation::Put { values, .. } | Mutation::Update { values, .. } => blob(&mut values[1].1),
        _ => panic!("expected a mutation with values"),
    }
}

pub(super) fn mutation_filter_bytes(command: &mut PluginCommand) -> &mut Vec<u8> {
    match mutation(command) {
        Mutation::Update { filter, .. }
        | Mutation::Delete { filter, .. }
        | Mutation::AssertRows { filter, .. } => predicate_bytes(filter),
        _ => panic!("expected a mutation with a filter"),
    }
}

const OPS: &[&str] = &["Eq", "Ne", "Gt", "Gte", "Lt", "Lte", "In"];
const REQUESTS: &[&str] = &["DataFetch", "DataCount", "DataWatch"];
const FILTER_MUTATIONS: &[&str] = &["Update", "Delete", "AssertRows"];

fn check_blob(
    wire: Value,
    path: &str,
    compact: bool,
    bytes: &[u8],
    extract: fn(&mut PluginCommand) -> &mut Vec<u8>,
) {
    check(wire.clone(), path, compact, bytes, true, extract);
    check(wire, path, compact, bytes, false, extract);
}

fn check_default(positional_def: bool, positional_attr: bool, bytes: &[u8]) {
    let (wire, path) = default_fixture(positional_def, positional_attr);
    check_blob(
        wire,
        &path,
        !positional_def && !positional_attr,
        bytes,
        default_bytes,
    );
}

fn check_request(tag: &str, positional: bool, operation: &str, nested: bool, bytes: &[u8]) {
    let (pred, suffix) = predicate(operation, nested);
    let (wire, path) = request_fixture(tag, positional, pred);
    check_blob(
        wire,
        &format!("{path}{suffix}"),
        !positional,
        bytes,
        request_bytes,
    );
}

fn check_mutation_filter(kind: &str, operation: &str, nested: bool, bytes: &[u8]) {
    let (pred, suffix) = predicate(operation, nested);
    let path = format!("/DataApply/mutations/1/{kind}/filter{suffix}");
    let wire = mutation_fixture(kind, pred);
    // Keep a distinct non-target value in the Update alongside its filter.
    let compact = kind != "Update" || nested || operation == "In";
    check_blob(wire, &path, compact, bytes, mutation_filter_bytes);
}

fn check_mutation_value(kind: &str, bytes: &[u8]) {
    let wire = mutation_fixture(kind, json!({"Eq":["body",{"Blob":[17]}]}));
    let path = format!("/DataApply/mutations/1/{kind}/values/1/1/Blob");
    check_blob(wire, &path, true, bytes, mutation_value_bytes);
}

#[test]
fn direct_and_action_containers_accept_empty_and_non_utf8_bytes() {
    for bytes in [&[][..], SMALL] {
        for slot in 0..4 {
            let (wire, path) = direct_fixture(slot);
            check_blob(wire, path, true, bytes, direct_bytes);
        }
        for container in 0..7 {
            for leaf in 0..9 {
                check_action(container, leaf, bytes);
            }
        }
    }
}

#[test]
fn named_and_positional_blob_slots_accept_both_input_shapes() {
    for bytes in [&[][..], SMALL] {
        for positional in [false, true] {
            for positional_attr in [false, true] {
                check_default(positional, positional_attr, bytes);
            }
            for command in REQUESTS {
                for operation in OPS {
                    for nested in [false, true] {
                        check_request(command, positional, operation, nested, bytes);
                    }
                }
            }
        }
        for kind in ["Put", "Update"] {
            check_mutation_value(kind, bytes);
        }
        for kind in FILTER_MUTATIONS {
            for operation in OPS {
                for nested in [false, true] {
                    check_mutation_filter(kind, operation, nested, bytes);
                }
            }
        }
    }
}

#[test]
fn action_arrays_are_required_in_legacy_containers() {
    let action = wrapped(wrapped(json!({"SearchInput":{"input":[0,128,255]}})));
    for container in 0..7 {
        let (mut wire, root) = action_container(container, action.clone());
        let mut decoded = decode_command(wire.clone()).unwrap();
        assert_eq!(action_bytes(&mut decoded), SMALL);
        if let PluginCommand::SetContextMenu { request_id, items } = decoded {
            assert_eq!(request_id.get(), 13);
            let item = &items[1];
            if container == 2 {
                assert_eq!(item.id.unwrap().get(), 23);
                assert_eq!(item.label, "named");
                assert_eq!(item.shortcut.as_deref(), Some("N"));
                assert_eq!(item.context["item"], "named");
                assert!(item.disabled && !item.separator);
            } else {
                assert_eq!(item.id.unwrap().get(), 24);
                assert_eq!(item.label, "positional");
                assert_eq!(item.shortcut.as_deref(), Some("P"));
                assert_eq!(item.context["item"], "positional");
                assert!(!item.disabled && item.separator);
            }
            assert!(items[2].actions.is_empty());
        }
        let path = format!("{root}/SkipConfirm/action/SkipConfirm/action/SearchInput/input");
        *wire.pointer_mut(&path).unwrap() = json!({"$yinz-bytes":"AID/"});
        if container == 0 {
            assert_eq!(action_bytes(&mut decode_command(wire).unwrap()), SMALL);
        } else {
            let error = decode_command(wire).unwrap_err();
            assert_eq!(error.to_string(), "decode plugin command");
            assert!(format!("{error:#}").contains("invalid type: map, expected a sequence"));
        }
    }
}

#[test]
fn positional_key_metadata_in_binding_and_write_action_decodes() {
    use yinz_types::data::{BareKey, KeyModifier};

    // Both the binding and the nested write carry a full Unicode scalar, even
    // though the write's payload is a byte array.
    for (binding, write) in [('k', 'p'), ('λ', '🦀'), ('𝄞', '書')] {
        let (mut action, suffix) = action_fixture(0);
        *action.pointer_mut(suffix).unwrap() = json!([0, 128, 255]);
        action["Write"]["key_with_modifier"][0]["Char"] = json!(write);
        let (mut wire, _) = action_container(1, action);
        wire["RebindKeys"]["keys_to_rebind"][0][1][0]["Char"] = json!(binding);
        let command = decode_command(wire).unwrap();
        let PluginCommand::RebindKeys { keys_to_rebind, .. } = &command else {
            panic!("expected RebindKeys");
        };
        let (_, key, actions) = &keys_to_rebind[0];
        assert_eq!(key.bare_key, BareKey::Char(binding));
        assert_eq!(key.key_modifiers, [KeyModifier::Alt].into());
        assert!(
            matches!(&actions[1], Action::Write { bytes, key_with_modifier: Some(key),
            is_kitty_keyboard_protocol: true } if bytes == SMALL && key.bare_key == BareKey::Char(write)
            && key.key_modifiers == [KeyModifier::Ctrl].into())
        );
        let encoded = crate::encode_command(command.clone()).unwrap();
        assert_eq!(decode_command(encoded).unwrap(), command);
    }
}

#[test]
fn bare_positional_menu_accepts_seventy_wrappers() {
    crate::command_tests::with_deep_serde_stack(|| {
        let mut action = json!({"SearchInput":{"input":[0,128,255]}});
        for _ in 0..70 {
            action = wrapped(action);
        }
        let (wire, _) = action_container(3, action);
        let PluginCommand::SetContextMenu { items, .. } = decode_command(wire).unwrap() else {
            panic!("expected SetContextMenu");
        };
        let mut action = &items[1].actions[0];
        for _ in 0..70 {
            let Action::SkipConfirm { action: inner } = action else {
                panic!("expected wrapper")
            };
            action = inner;
        }
        assert!(matches!(action, Action::SearchInput { input } if input == SMALL));
    });
}

#[test]
fn ordinary_struct_sequences_do_not_enable_struct_variant_sequences() {
    let (pred, _) = comparison("Eq");
    assert!(decode_command(mutation_fixture("Update", pred.clone())).is_ok());
    for wire in [
        json!({"DataApply":{"mutations":[{"Update":["blobs",pred,[],null]}]}}),
        json!({"FsWrite":["/data/out",[0],false,false]}),
        json!({"RunAction":[{"SkipConfirm":[{"SearchInput":{"input":[0]}}]},{}]}),
        json!({"RunAction":[{"SearchInput":[[0]]},{}]}),
        json!({"SetContextMenu":[13,[]]}),
    ] {
        let error = decode_command(wire).unwrap_err();
        assert_eq!(error.to_string(), "decode plugin command");
        assert!(
            format!("{error:#}").contains("expected struct variant"),
            "{error:#}"
        );
    }
}

macro_rules! large_direct_tests {
    ($($name:ident: $slot:literal),+ $(,)?) => {$(
        #[test]
        fn $name() {
            let (wire, path) = direct_fixture($slot);
            check_blob(wire, path, true, &pattern(LIMIT), direct_bytes);
        }
    )+};
}

large_direct_tests!(
    large_max_size_write: 0,
    large_max_size_write_to_pane_id: 1,
    large_max_size_web_request: 2,
    large_max_size_fs_write: 3,
);

// RunAction supports compact markers for every leaf. The other containers
// all use legacy arrays, so repeat only Write at full size in each one.
macro_rules! large_action_tests {
    ($($name:ident: $leaf:literal $(; $case:ident: $container:literal)*),+ $(,)?) => {$(
        mod $name {
            use super::*;

            #[test]
            fn run_action() {
                check_action(0, $leaf, &pattern(LIMIT));
            }

            $(
                #[test]
                fn $case() {
                    check_action($container, $leaf, &pattern(LIMIT));
                }
            )*
        }
    )+};
}

large_action_tests!(
    large_max_size_action_write: 0; rebind: 1; menu_named: 2; menu_positional: 3,
    large_max_size_action_write_to_pane_id: 1,
    large_max_size_action_pane_name_input: 2,
    large_max_size_action_tab_name_input: 3,
    large_max_size_action_search_input: 4,
    large_max_size_action_rename_terminal: 5,
    large_max_size_action_rename_plugin: 6,
    large_max_size_action_rename_tab: 7,
    large_max_size_action_rename_pane: 8,
);

macro_rules! large_defaults {
    ($($name:ident: $def:literal, $attr:literal);+ $(;)?) => {$(
        #[test]
        fn $name() {
            check_default($def, $attr, &pattern(LIMIT));
        }
    )+};
}

large_defaults!(
    large_max_size_default_named: false, false;
    large_max_size_default_positional_def: true, false;
    large_max_size_default_positional_attr: false, true;
    large_max_size_default_positional_both: true, true;
);

// Eq and In cover scalar and list Blob paths in every layout. Exercise the
// other scalar tags at the limit once and in every layout with small inputs.
macro_rules! large_predicate_tests {
    ($($module:ident $(; $name:ident: $op:literal)* => $check:expr),+ $(,)?) => {$(
        mod $module {
            use super::*;

            fn check_filters(operation: &str) {
                let bytes = pattern(LIMIT);
                for nested in [false, true] {
                    ($check)(operation, nested, &bytes);
                }
            }

            large_predicate_tests!(@operations
                eq: "Eq", in_list: "In", $($name: $op,)*
            );
        }
    )+};
    (@operations $($name:ident: $operation:literal),+ $(,)?) => {$(
        #[test]
        fn $name() {
            check_filters($operation);
        }
    )+};
}

large_predicate_tests!(
    large_max_size_fetch_named; ne: "Ne"; gt: "Gt"; gte: "Gte"; lt: "Lt"; lte: "Lte" =>
        |op, nested, bytes| check_request("DataFetch", false, op, nested, bytes),
    large_max_size_fetch_positional => |op, nested, bytes| check_request("DataFetch", true, op, nested, bytes),
    large_max_size_count_named => |op, nested, bytes| check_request("DataCount", false, op, nested, bytes),
    large_max_size_count_positional => |op, nested, bytes| check_request("DataCount", true, op, nested, bytes),
    large_max_size_watch_named => |op, nested, bytes| check_request("DataWatch", false, op, nested, bytes),
    large_max_size_watch_positional => |op, nested, bytes| check_request("DataWatch", true, op, nested, bytes),
    large_max_size_update_filters => |op, nested, bytes| check_mutation_filter("Update", op, nested, bytes),
    large_max_size_delete_filters => |op, nested, bytes| check_mutation_filter("Delete", op, nested, bytes),
    large_max_size_assert_rows_filters => |op, nested, bytes| check_mutation_filter("AssertRows", op, nested, bytes),
);

#[test]
fn large_max_size_mutation_values() {
    let bytes = pattern(LIMIT);
    for kind in ["Put", "Update"] {
        check_mutation_value(kind, &bytes);
    }
}

#[test]
fn large_direct_write_accepts_legacy_array_above_marker_cap() {
    let (wire, path) = direct_fixture(0);
    check(wire, path, true, &pattern(LIMIT + 1), false, direct_bytes);
}

fn assert_oversize(wire: Value, context: &str) {
    let error = decode_command(wire).unwrap_err();
    assert_eq!(error.to_string(), context);
    assert!(format!("{error:#}").contains("binary payload exceeds 64 MiB"));
}

#[test]
fn large_bounded_over_cap_direct_marker() {
    assert_oversize(
        json!({"Write":marker(&pattern(LIMIT + 1))}),
        "decode command bytes",
    );
}

fn oversize_blob(payload: Value) {
    let (mut wire, path) = default_fixture(false, false);
    *wire.pointer_mut(&path).unwrap() = payload;
    assert_oversize(wire, "decode plugin command");
}

#[test]
fn large_bounded_over_cap_blob_marker() {
    oversize_blob(marker(&pattern(LIMIT + 1)));
}

#[test]
fn large_bounded_over_cap_blob_array() {
    oversize_blob(array(&pattern(LIMIT + 1)));
}
