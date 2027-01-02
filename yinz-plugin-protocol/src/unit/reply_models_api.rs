#![forbid(unsafe_code)]

use serde_json::{json, Number, Value};
use std::{ffi::OsStr, path::PathBuf};
use yinz_plugin_protocol::{
    decode_command, decode_pick_request_reply, decode_reply, encode_command,
    encode_pick_request_reply, encode_reply, has_typed_reply, SuccessReply,
};
use yinz_types::{
    configuration::{
        ActionPropertyValue, ConfigurationSetting, ConfigurationSnapshot, Node, Patch,
    },
    data::{CommandType, PaneId, PluginCommand},
    pick::{PickCommand, PickKind, PickOptions, PickRequest},
    project_config::{ProjectConfig, Snapshot},
    session_destination::{ClientReply, Destination, Entry, Inventory},
};

const CURRENT_PICK_REPLY: &str = r#"{"options":{"kind":"file","roots":["/work/src"],"extensions":["rs","tar.gz"],"hidden":true,"timeoutMs":1500},"cwd":"/work"}"#;
const DIRECTORY_PICK_REPLY: &str = r#"{"options":{"kind":"directory","roots":null,"extensions":null,"hidden":null,"timeoutMs":null},"cwd":"/work"}"#;
const ZERO_TIMEOUT_PICK_REPLY: &str = r#"{"options":{"kind":"file","roots":["/work/src"],"extensions":[],"hidden":false,"timeoutMs":0},"cwd":"/work/./repo//"}"#;
const INVALID_PICK_EXTENSIONS: [&str; 9] =
    ["", ".rs", "r\0s", "r/s", "r\\s", "r*s", "r?s", "r[s", "r]s"];

fn pick_request_selector() -> PickCommand {
    let PluginCommand::Pick(request) = decode_command(json!({"Pick": "Request"})).unwrap() else {
        panic!("expected a Pick command");
    };
    assert_eq!(request, PickCommand::Request);
    request
}

fn assert_json_bytes(wire: &Value, expected: &str) {
    assert_eq!(serde_json::to_vec(wire).unwrap(), expected.as_bytes());
}

#[test]
fn scoped_pick_request_current_contract() {
    let request = pick_request_selector();
    assert_eq!(
        decode_pick_request_reply(&request, Value::Null).unwrap(),
        None
    );
    assert_json_bytes(&encode_pick_request_reply(&request, None).unwrap(), "null");

    let wire = serde_json::from_str(CURRENT_PICK_REPLY).unwrap();
    assert_eq!(
        decode_pick_request_reply(&request, wire).unwrap(),
        Some(PickRequest {
            options: PickOptions {
                kind: PickKind::File,
                roots: Some(vec!["/work/src".into()]),
                extensions: Some(vec!["rs".into(), "tar.gz".into()]),
                hidden: Some(true),
                timeout_ms: Some(1500),
            },
            cwd: PathBuf::from("/work"),
        })
    );
    let file = PickRequest {
        options: PickOptions {
            kind: PickKind::File,
            roots: Some(vec!["/work/src".into()]),
            extensions: Some(vec!["rs".into(), "tar.gz".into()]),
            hidden: Some(true),
            timeout_ms: Some(1500),
        },
        cwd: PathBuf::from("/work"),
    };
    let encoded = encode_pick_request_reply(&request, Some(&file)).unwrap();
    assert_json_bytes(&encoded, CURRENT_PICK_REPLY);
    let shared = encode_reply(&CommandType::Pick, SuccessReply::Json(encoded.clone())).unwrap();
    assert_json_bytes(&shared, CURRENT_PICK_REPLY);
    assert_eq!(
        decode_reply(&CommandType::Pick, shared).unwrap(),
        SuccessReply::Json(encoded)
    );

    let maximum = PickRequest {
        options: PickOptions {
            kind: PickKind::File,
            roots: Some(vec!["/work/src".into()]),
            extensions: Some(vec!["rs".into(), "tar.gz".into()]),
            hidden: Some(true),
            timeout_ms: Some(u64::MAX),
        },
        cwd: PathBuf::from("/work"),
    };
    assert_json_bytes(
        &encode_pick_request_reply(&request, Some(&maximum)).unwrap(),
        r#"{"options":{"kind":"file","roots":["/work/src"],"extensions":["rs","tar.gz"],"hidden":true,"timeoutMs":18446744073709551615},"cwd":"/work"}"#,
    );

    let wire = serde_json::from_str(DIRECTORY_PICK_REPLY).unwrap();
    assert_eq!(
        decode_pick_request_reply(&request, wire).unwrap(),
        Some(PickRequest {
            options: PickOptions {
                kind: PickKind::Directory,
                roots: None,
                extensions: None,
                hidden: None,
                timeout_ms: None,
            },
            cwd: PathBuf::from("/work"),
        })
    );
    let mut directory = PickRequest {
        options: PickOptions {
            kind: PickKind::Directory,
            roots: None,
            extensions: None,
            hidden: None,
            timeout_ms: None,
        },
        cwd: PathBuf::from("/work"),
    };
    assert_json_bytes(
        &encode_pick_request_reply(&request, Some(&directory)).unwrap(),
        DIRECTORY_PICK_REPLY,
    );

    let wire = serde_json::from_str(ZERO_TIMEOUT_PICK_REPLY).unwrap();
    let decoded = decode_pick_request_reply(&request, wire).unwrap().unwrap();
    assert_eq!(
        decoded,
        PickRequest {
            options: PickOptions {
                kind: PickKind::File,
                roots: Some(vec!["/work/src".into()]),
                extensions: Some(Vec::new()),
                hidden: Some(false),
                timeout_ms: Some(0),
            },
            cwd: PathBuf::from("/work/./repo//"),
        }
    );
    assert_eq!(decoded.cwd.as_os_str(), OsStr::new("/work/./repo//"));
    for literal in [
        r#"{"options":{"kind":"file","roots":["/work/src"]},"cwd":"/work/./repo//"}"#,
        r#"{"options":{"kind":"file","roots":["/work/src"],"extensions":null,"hidden":null,"timeoutMs":null},"cwd":"/work/./repo//"}"#,
    ] {
        let wire = serde_json::from_str(literal).unwrap();
        assert_eq!(
            decode_pick_request_reply(&request, wire).unwrap(),
            Some(PickRequest {
                options: PickOptions {
                    kind: PickKind::File,
                    roots: Some(vec!["/work/src".into()]),
                    extensions: None,
                    hidden: None,
                    timeout_ms: None,
                },
                cwd: PathBuf::from("/work/./repo//"),
            })
        );
    }
    let zero_timeout = PickRequest {
        options: PickOptions {
            kind: PickKind::File,
            roots: Some(vec!["/work/src".into()]),
            extensions: Some(Vec::new()),
            hidden: Some(false),
            timeout_ms: Some(0),
        },
        cwd: PathBuf::from("/work/./repo//"),
    };
    assert_json_bytes(
        &encode_pick_request_reply(&request, Some(&zero_timeout)).unwrap(),
        ZERO_TIMEOUT_PICK_REPLY,
    );

    for roots in [vec![], vec!["one", "two"], vec![""], vec!["/work/\0src"]] {
        let mut invalid = file.clone();
        invalid.options.roots = Some(roots.into_iter().map(str::to_owned).collect());
        assert!(
            encode_pick_request_reply(&request, Some(&invalid)).is_err(),
            "{invalid:?}"
        );
    }
    for extension in INVALID_PICK_EXTENSIONS {
        let mut invalid = file.clone();
        invalid.options.extensions = Some(vec![extension.into()]);
        assert!(
            encode_pick_request_reply(&request, Some(&invalid)).is_err(),
            "{extension:?}"
        );
    }
    for extensions in [vec![], vec!["rs".into()]] {
        directory.options.extensions = Some(extensions);
        assert!(
            encode_pick_request_reply(&request, Some(&directory)).is_err(),
            "{directory:?}"
        );
    }

    for kind in [json!({"file": null}), json!({"directory": null})] {
        let wire = json!({"options": {"kind": kind}, "cwd": "/work"});
        assert!(
            decode_pick_request_reply(&request, wire.clone()).is_err(),
            "{wire}"
        );
        assert_eq!(
            encode_reply(&CommandType::Pick, SuccessReply::Json(wire.clone())).unwrap(),
            wire
        );
        assert_eq!(
            decode_reply(&CommandType::Pick, wire.clone()).unwrap(),
            SuccessReply::Json(wire)
        );
    }

    #[cfg(unix)]
    {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};
        let invalid_cwd = PickRequest {
            cwd: OsString::from_vec(b"/work/\xff".to_vec()).into(),
            ..file
        };
        let error = encode_pick_request_reply(&request, Some(&invalid_cwd)).unwrap_err();
        assert_eq!(error.to_string(), "encoding Pick(Request) success reply");
        assert_eq!(
            error.root_cause().to_string(),
            "path contains invalid UTF-8 characters"
        );
    }
}

#[test]
fn scoped_pick_request_legacy_contract() {
    let request = pick_request_selector();
    let expected = PickRequest {
        options: PickOptions {
            kind: PickKind::File,
            roots: Some(
                ["/legacy/src", "other", "/legacy/src", "./vendor"]
                    .map(str::to_owned)
                    .into(),
            ),
            extensions: Some(vec!["rs".into(), "tar.gz".into()]),
            hidden: Some(true),
            timeout_ms: Some(u64::MAX),
        },
        cwd: PathBuf::from("/legacy"),
    };
    for literal in [
        r#"{"options":{"kind":"file","roots":["/legacy/src","other","/legacy/src","./vendor"],"extensions":["rs","tar.gz"],"hidden":true,"recursive":true,"timeoutMs":18446744073709551615},"cwd":"/legacy"}"#,
        r#"{"options":{"kind":"file","roots":["/legacy/src","other","/legacy/src","./vendor"],"extensions":["rs","tar.gz"],"hidden":true,"recursive":false,"timeoutMs":18446744073709551615},"cwd":"/legacy"}"#,
        r#"{"options":{"kind":"file","roots":["/legacy/src","other","/legacy/src","./vendor"],"extensions":["rs","tar.gz"],"hidden":true,"recursive":null,"timeoutMs":18446744073709551615},"cwd":"/legacy"}"#,
        r#"{"options":{"kind":"file","roots":["/legacy/src","other","/legacy/src","./vendor"],"extensions":["rs","tar.gz"],"hidden":true,"timeoutMs":18446744073709551615},"cwd":"/legacy"}"#,
    ] {
        let decoded =
            decode_pick_request_reply(&request, serde_json::from_str(literal).unwrap()).unwrap();
        assert_eq!(decoded.as_ref(), Some(&expected));
        assert!(encode_pick_request_reply(&request, decoded.as_ref()).is_err());
    }
    assert!(encode_pick_request_reply(&request, Some(&expected)).is_err());

    for literal in [
        r#"{"options":{"kind":"file","recursive":true},"cwd":"/legacy"}"#,
        r#"{"options":{"kind":"file","roots":null,"extensions":null,"hidden":null,"recursive":false,"timeoutMs":null},"cwd":"/legacy"}"#,
    ] {
        let wire = serde_json::from_str(literal).unwrap();
        assert_eq!(
            decode_pick_request_reply(&request, wire).unwrap(),
            Some(PickRequest {
                options: PickOptions {
                    kind: PickKind::File,
                    roots: None,
                    extensions: None,
                    hidden: None,
                    timeout_ms: None,
                },
                cwd: PathBuf::from("/legacy"),
            })
        );
    }

    let single = json!({"options": {"kind": "file", "roots": ["/legacy/src"], "extensions": [],
        "hidden": false, "recursive": true, "timeoutMs": 0}, "cwd": "/legacy"});
    let decoded = decode_pick_request_reply(&request, single)
        .unwrap()
        .unwrap();
    let expected = PickRequest {
        options: PickOptions {
            kind: PickKind::File,
            roots: Some(vec!["/legacy/src".into()]),
            extensions: Some(Vec::new()),
            hidden: Some(false),
            timeout_ms: Some(0),
        },
        cwd: PathBuf::from("/legacy"),
    };
    assert_eq!(decoded, expected);
    let current_bytes = r#"{"options":{"kind":"file","roots":["/legacy/src"],"extensions":[],"hidden":false,"timeoutMs":0},"cwd":"/legacy"}"#;
    assert_json_bytes(
        &encode_pick_request_reply(&request, Some(&decoded)).unwrap(),
        current_bytes,
    );
    assert_json_bytes(
        &encode_pick_request_reply(&request, Some(&expected)).unwrap(),
        current_bytes,
    );

    let mixed_roots = serde_json::from_str(
        r#"{"options":{"kind":"file","roots":["/legacy/src",""],"recursive":true},"cwd":"/legacy"}"#,
    )
    .unwrap();
    let error = decode_pick_request_reply(&request, mixed_roots).unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "validating Pick(Request) success reply: roots must be a nonempty list and each entry must be nonempty and NUL-free"
    );

    let assert_invalid_options = |options| {
        let mut wire = json!({"options": options, "cwd": "/legacy"});
        assert!(
            decode_pick_request_reply(&request, wire.clone()).is_err(),
            "{wire}"
        );
        wire["options"]["recursive"] = json!(true);
        assert!(
            decode_pick_request_reply(&request, wire.clone()).is_err(),
            "{wire}"
        );
    };
    for roots in [
        json!([]),
        json!("path"),
        json!({"0": "path"}),
        json!(["valid", ""]),
        json!(["valid", "invalid\0path"]),
        json!(["valid", 7]),
    ] {
        assert_invalid_options(json!({"kind": "file", "roots": roots}));
    }
    for extensions in [json!("rs"), json!([true])]
        .into_iter()
        .chain(INVALID_PICK_EXTENSIONS.map(|extension| json!([extension])))
    {
        assert_invalid_options(json!({"kind": "file", "extensions": extensions}));
    }
    for extensions in [json!([]), json!(["rs"])] {
        assert_invalid_options(json!({"kind": "directory", "extensions": extensions}));
    }
    for timeout in [
        "-1",
        "1.5",
        "1.0",
        "18446744073709551616",
        r#""2500""#,
        "false",
    ] {
        let timeout: Value = serde_json::from_str(timeout).unwrap();
        let wire = json!({"options": {"kind": "file", "timeoutMs": timeout, "recursive": true}, "cwd": "/legacy"});
        assert!(
            decode_pick_request_reply(&request, wire.clone()).is_err(),
            "{wire}"
        );
    }
    for wire in [
        json!({"cwd": "/legacy"}),
        json!({"options": {"kind": "file"}}),
        json!({"options": {"kind": "file"}, "cwd": false}),
        json!({"options": {"kind": "file"}, "cwd": "/legacy", "extra": null}),
        json!({"options": {"kind": "file"}, "cwd": "/legacy", "recursive": null}),
        json!({"options": {"kind": "file", "recursive": "true"}, "cwd": "/legacy"}),
        json!({"options": {"kind": "file", "hidden": "true"}, "cwd": "/legacy"}),
        json!({"options": {"kind": "file", "extra": null}, "cwd": "/legacy"}),
        json!({"options": {"kind": "other"}, "cwd": "/legacy"}),
        json!({"options": {}, "cwd": "/legacy"}),
        json!({"options": null, "cwd": "/legacy"}),
        json!({"options": ["file", null, null, null, null], "cwd": "/legacy"}),
        json!([{"kind": "file"}, "/legacy"]),
        json!({"Ok": {"options": {"kind": "file"}, "cwd": "/legacy"}}),
        json!({"Err": "picker failed"}),
        json!("/legacy"),
        json!(false),
        json!(1),
    ] {
        assert!(
            decode_pick_request_reply(&request, wire.clone()).is_err(),
            "{wire}"
        );
    }
}

#[test]
fn shared_pick_legacy_request_is_opaque() {
    let literal = r#"{"options":{"kind":"file","roots":["/legacy/src","other"],"extensions":["rs","tar.gz"],"hidden":true,"recursive":true,"timeoutMs":2500},"cwd":"/legacy"}"#;
    let expected: Value = serde_json::from_str(literal).unwrap();
    let source: Value = serde_json::from_str(literal).unwrap();
    let assert_unchanged = |wire: &Value| {
        assert_eq!(wire, &expected);
        assert_json_bytes(wire, literal);
    };
    let kind = CommandType::Pick;
    assert!(!has_typed_reply(&kind));

    let encoded = encode_reply(&kind, SuccessReply::Json(source.clone())).unwrap();
    assert_unchanged(&encoded);
    assert_unchanged(&source);

    let SuccessReply::Json(direct) = decode_reply(&kind, source.clone()).unwrap() else {
        panic!("expected an opaque Pick reply");
    };
    assert_unchanged(&direct);
    assert_unchanged(&source);

    let SuccessReply::Json(after_encode) = decode_reply(&kind, encoded).unwrap() else {
        panic!("expected an opaque Pick reply");
    };
    assert_unchanged(&after_encode);
    assert_unchanged(&source);
}

fn decode_pick_start(options: Value) -> anyhow::Result<PluginCommand> {
    decode_command(json!({"Pick": {"Start": {"request_id": "check", "options": options}}}))
}

#[test]
fn pick_start_input_contract() {
    let start = PickCommand::Start {
        request_id: "check".into(),
        options: PickOptions {
            kind: PickKind::File,
            roots: Some(vec!["/work/src".into()]),
            extensions: Some(vec!["rs".into(), "tar.gz".into()]),
            hidden: Some(true),
            timeout_ms: Some(1500),
        },
    };
    let literal = r#"{"Pick":{"Start":{"request_id":"check","options":{"kind":"file","roots":["/work/src"],"extensions":["rs","tar.gz"],"hidden":true,"timeoutMs":1500}}}}"#;
    let expected = PluginCommand::Pick(start.clone());
    assert_eq!(
        decode_command(serde_json::from_str(literal).unwrap()).unwrap(),
        expected
    );
    assert_eq!(
        decode_pick_start(json!({"kind": {"file": null}, "roots": ["/work/src"],
            "extensions": ["rs", "tar.gz"], "hidden": true, "timeoutMs": 1500}))
        .unwrap(),
        expected,
    );
    assert_json_bytes(&encode_command(expected).unwrap(), literal);

    let error =
        decode_pick_start(json!({"kind": "file", "roots": ["/work/src"], "recursive": true}))
            .unwrap_err();
    assert!(
        error
            .root_cause()
            .to_string()
            .contains("unknown field `recursive`"),
        "{error:#}"
    );

    const ROOT_ERROR: &str = "roots must contain exactly one nonempty starting path without NUL";
    const DIRECTORY_ERROR: &str = "extensions are only supported for file picks";
    const EXTENSION_ERROR: &str =
        "extensions must be literal suffixes without leading dots or glob syntax";
    for (options, expected) in [
        (
            json!({"kind": "file", "roots": ["/work/src"], "extensions": ["tar.gz"]}),
            Ok(()),
        ),
        (json!({"kind": "directory"}), Ok(())),
        (json!({"kind": "file", "roots": []}), Err(ROOT_ERROR)),
        (
            json!({"kind": "file", "roots": ["one", "two"]}),
            Err(ROOT_ERROR),
        ),
        (json!({"kind": "file", "roots": [""]}), Err(ROOT_ERROR)),
        (
            json!({"kind": "file", "roots": ["bad\0root"]}),
            Err(ROOT_ERROR),
        ),
        (
            json!({"kind": "directory", "roots": ["one"], "extensions": []}),
            Err(DIRECTORY_ERROR),
        ),
        (
            json!({"kind": "file", "roots": ["one"], "extensions": [".rs"]}),
            Err(EXTENSION_ERROR),
        ),
        (
            json!({"kind": "directory", "roots": [], "extensions": []}),
            Err(ROOT_ERROR),
        ),
        (
            json!({"kind": "file", "roots": ["one", "two"], "extensions": [".rs"]}),
            Err(ROOT_ERROR),
        ),
    ] {
        let PluginCommand::Pick(PickCommand::Start {
            options: decoded, ..
        }) = decode_pick_start(options.clone()).unwrap()
        else {
            panic!("expected a Pick(Start) command");
        };
        assert_eq!(
            decoded.validate(),
            expected.map_err(str::to_owned),
            "{options}"
        );
    }

    let populated_wire: Value = serde_json::from_str(CURRENT_PICK_REPLY).unwrap();
    let populated = PickRequest {
        options: PickOptions {
            kind: PickKind::File,
            roots: Some(vec!["/work/src".into()]),
            extensions: Some(vec!["rs".into(), "tar.gz".into()]),
            hidden: Some(true),
            timeout_ms: Some(1500),
        },
        cwd: PathBuf::from("/work"),
    };
    for wrong in [
        start,
        PickCommand::Cancel {
            request_id: "check".into(),
            timeout: false,
        },
        PickCommand::Attach {
            pane_id: PaneId::from_legacy(1, false),
        },
        PickCommand::Complete { result: Ok(None) },
    ] {
        for wire in [Value::Null, populated_wire.clone()] {
            assert!(
                decode_pick_request_reply(&wrong, wire).is_err(),
                "{wrong:?}"
            );
        }
        for value in [None, Some(&populated)] {
            assert!(
                encode_pick_request_reply(&wrong, value).is_err(),
                "{wrong:?}"
            );
        }
    }
}

fn node(name: &str, arguments: Vec<Value>) -> Node {
    Node {
        name: name.into(),
        arguments,
        properties: Default::default(),
        children: vec![],
    }
}

fn inspect_configuration_wire() -> Value {
    json!({
        "revision": "39b2",
        "catalog": [{
            "name": "background_opacity", "label": "Background opacity", "kind": "number",
            "choices": [], "minimum": 0, "maximum": 100,
            "help": "Set background opacity.", "timing": "Live"
        }],
        "saved": [{"name": "background_opacity", "arguments": [82], "properties": {}, "children": []}],
        "clients": {
            "7": [{"name": "background_opacity", "arguments": [75], "properties": {}, "children": []}]
        },
        "overrides": [{
            "reset": false, "path": ["background_opacity"],
            "node": {"name": "background_opacity", "arguments": [75], "properties": {}, "children": []}
        }],
        "notice": "",
        "actions": [{"name": "SwitchSession", "arguments": [], "properties": {}, "children": []}],
        "action_properties": {"SwitchSession": {"name": "dev", "pane_id": 3, "is_plugin": false}},
        "action_children": {
            "NewTab": [{"name": "name", "arguments": ["work"], "properties": {}, "children": []}]
        },
        "sections": ["keybinds", "env"],
        "section_timing": {"env": "On next session start"},
        "templates": {
            "keybinds/*": [{"name": "bind", "arguments": ["Ctrl a"], "properties": {}, "children": [
                {"name": "Quit", "arguments": [], "properties": {}, "children": []}
            ]}]
        }
    })
}

#[test]
fn inspect_configuration_snapshot() {
    let wire = inspect_configuration_wire();
    let effective = node("background_opacity", vec![json!(75)]);
    let expected = ConfigurationSnapshot {
        revision: "39b2".into(),
        catalog: vec![ConfigurationSetting {
            name: "background_opacity".into(),
            label: "Background opacity".into(),
            kind: "number".into(),
            choices: vec![],
            minimum: Some(0),
            maximum: Some(100),
            help: "Set background opacity.".into(),
            timing: "Live".into(),
            path: vec![],
            default: String::new(),
            category: String::new(),
            range: None,
        }],
        saved: vec![node("background_opacity", vec![json!(82)])],
        clients: [("7".into(), vec![effective.clone()])].into(),
        overrides: vec![Patch {
            reset: false,
            path: vec!["background_opacity".into()],
            node: Some(effective),
        }],
        notice: String::new(),
        actions: vec![node("SwitchSession", vec![])],
        action_properties: [(
            "SwitchSession".into(),
            [
                ("name".into(), ActionPropertyValue::String("dev".into())),
                ("pane_id".into(), ActionPropertyValue::Number(3.into())),
                ("is_plugin".into(), ActionPropertyValue::Bool(false)),
            ]
            .into(),
        )]
        .into(),
        action_children: [("NewTab".into(), vec![node("name", vec![json!("work")])])].into(),
        sections: vec!["keybinds".into(), "env".into()],
        section_timing: [("env".into(), "On next session start".into())].into(),
        managed: vec![],
        templates: [(
            "keybinds/*".into(),
            vec![Node {
                children: vec![node("Quit", vec![])],
                ..node("bind", vec![json!("Ctrl a")])
            }],
        )]
        .into(),
    };
    let decoded: ConfigurationSnapshot = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(decoded, expected);
    assert_eq!(serde_json::to_value(decoded).unwrap(), wire);
}

#[test]
fn edit_configuration_snapshot() {
    let wire = json!({
        "revision": "a91c",
        "catalog": [{
            "name": "pane_frame_style", "label": "Pane frame style", "kind": "choice",
            "choices": ["full", "titles", "none"], "minimum": null, "maximum": null,
            "help": "Set the pane frame style.", "timing": "Live",
            "path": ["ui", "pane_frame_style"], "default": "titles", "category": "Appearance",
            "range": [-0.5, 2.0]
        }],
        "saved": [{"name": "pane_frame_style", "arguments": ["full"], "properties": {}, "children": []}],
        "clients": {
            "42": [{"name": "pane_frame_style", "arguments": ["titles"], "properties": {}, "children": []}]
        },
        "overrides": [{
            "reset": false, "path": ["pane_frame_style"],
            "node": {"name": "pane_frame_style", "arguments": ["titles"], "properties": {}, "children": []}
        }],
        "notice": "Applied to this session, including future clients",
        "actions": [{"name": "MessagePlugin", "arguments": ["worker"], "properties": {}, "children": []}],
        "action_properties": {"MessagePlugin": {"cwd": "/work", "in_place": true, "timeout": 1.25}},
        "action_children": {
            "Run": [{"name": "cwd", "arguments": ["/work"], "properties": {}, "children": []}]
        },
        "sections": ["ui", "env"],
        "section_timing": {"env": "On next session start"},
        "templates": {
            "ui/pane_frames": [{"name": "rounded_corners", "arguments": [true], "properties": {}, "children": []}]
        },
        "managed": [["ui", "pane_frame_style"], ["keybinds"]]
    });
    let effective = node("pane_frame_style", vec![json!("titles")]);
    let expected = ConfigurationSnapshot {
        revision: "a91c".into(),
        catalog: vec![ConfigurationSetting {
            name: "pane_frame_style".into(),
            label: "Pane frame style".into(),
            kind: "choice".into(),
            choices: ["full", "titles", "none"].map(str::to_owned).into(),
            minimum: None,
            maximum: None,
            help: "Set the pane frame style.".into(),
            timing: "Live".into(),
            path: vec!["ui".into(), "pane_frame_style".into()],
            default: "titles".into(),
            category: "Appearance".into(),
            range: Some([-0.5, 2.0]),
        }],
        saved: vec![node("pane_frame_style", vec![json!("full")])],
        clients: [("42".into(), vec![effective.clone()])].into(),
        overrides: vec![Patch {
            reset: false,
            path: vec!["pane_frame_style".into()],
            node: Some(effective),
        }],
        notice: "Applied to this session, including future clients".into(),
        actions: vec![node("MessagePlugin", vec![json!("worker")])],
        action_properties: [(
            "MessagePlugin".into(),
            [
                ("cwd".into(), ActionPropertyValue::String("/work".into())),
                ("in_place".into(), ActionPropertyValue::Bool(true)),
                (
                    "timeout".into(),
                    ActionPropertyValue::Number(Number::from_f64(1.25).unwrap()),
                ),
            ]
            .into(),
        )]
        .into(),
        action_children: [("Run".into(), vec![node("cwd", vec![json!("/work")])])].into(),
        sections: vec!["ui".into(), "env".into()],
        section_timing: [("env".into(), "On next session start".into())].into(),
        managed: vec![
            vec!["ui".into(), "pane_frame_style".into()],
            vec!["keybinds".into()],
        ],
        templates: [(
            "ui/pane_frames".into(),
            vec![node("rounded_corners", vec![json!(true)])],
        )]
        .into(),
    };
    let decoded: ConfigurationSnapshot = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(decoded, expected);
    assert_eq!(serde_json::to_value(decoded).unwrap(), wire);
}

#[test]
fn configuration_snapshot_validates_templates_and_keeps_open_node_leaves() {
    let wire = inspect_configuration_wire();
    let mut empty = wire.clone();
    empty["templates"] = json!({});
    assert!(serde_json::from_value::<ConfigurationSnapshot>(empty)
        .unwrap()
        .templates
        .is_empty());

    let mut missing = wire.clone();
    missing.as_object_mut().unwrap().remove("templates");
    assert!(serde_json::from_value::<ConfigurationSnapshot>(missing).is_err());

    for templates in [
        json!([]),
        json!({"keybinds/*": {"name": "bind"}}),
        json!({"keybinds/*": [{"name": "bind", "children": [false]}]}),
        json!({"keybinds/*": [{"name": "bind", "children": [{"arguments": []}]}]}),
        json!({"keybinds/*": [{"name": "bind", "children": [{"name": "Quit", "extra": true}]}]}),
    ] {
        let mut malformed = wire.clone();
        malformed["templates"] = templates;
        assert!(serde_json::from_value::<ConfigurationSnapshot>(malformed).is_err());
    }
    for scalar in [json!(null), json!([]), json!({})] {
        let mut malformed = wire.clone();
        malformed["action_properties"]["SwitchSession"]["name"] = scalar;
        assert!(serde_json::from_value::<ConfigurationSnapshot>(malformed).is_err());
    }

    let mut minimal = wire;
    minimal["templates"] = json!({
        "keybinds/*": [{
            "name": "bind", "arguments": [{"key": "Ctrl a"}, null, [1, 2]],
            "properties": {"metadata": [false, {"source": null}]},
            "children": [{"name": "Quit"}]
        }]
    });
    let decoded: ConfigurationSnapshot = serde_json::from_value(minimal).unwrap();
    assert_eq!(
        serde_json::to_value(&decoded.templates).unwrap(),
        json!({
            "keybinds/*": [{
                "name": "bind", "arguments": [{"key": "Ctrl a"}, null, [1, 2]],
                "properties": {"metadata": [false, {"source": null}]},
                "children": [{"name": "Quit", "arguments": [], "properties": {}, "children": []}]
            }]
        })
    );
}

fn assert_project_snapshot(wire: Value, expected: Snapshot, canonical: Value) {
    let decoded: Snapshot = serde_json::from_value(wire).unwrap();
    assert_eq!(decoded.root, expected.root);
    assert_eq!(decoded.source, expected.source);
    assert_eq!(decoded.config, expected.config);
    assert_eq!(decoded.error, expected.error);
    assert_eq!(serde_json::to_value(decoded).unwrap(), canonical);
}

#[test]
fn project_config_read_snapshot() {
    let wire = json!({
        "root": "/work/project", "source": "merge_queue { push false; }",
        "config": {"default_branch": "main", "sections": {
            "merge_queue": {"name": "merge_queue", "arguments": [], "properties": {}, "children": [
                {"name": "push", "arguments": [false], "properties": {}, "children": []}
            ]}
        }},
        "error": null
    });
    assert_project_snapshot(
        wire.clone(),
        Snapshot {
            root: "/work/project".into(),
            source: Some("merge_queue { push false; }".into()),
            config: ProjectConfig {
                default_branch: Some("main".into()),
                sections: [(
                    "merge_queue".into(),
                    Node {
                        children: vec![node("push", vec![json!(false)])],
                        ..node("merge_queue", vec![])
                    },
                )]
                .into(),
            },
            error: None,
        },
        wire,
    );
    assert_project_snapshot(
        json!({"root": "/work/missing", "source": null, "config": {"default_branch": null}, "error": null}),
        Snapshot {
            root: "/work/missing".into(),
            source: None,
            config: ProjectConfig {
                default_branch: None,
                sections: Default::default(),
            },
            error: None,
        },
        json!({"root": "/work/missing", "source": null, "config": {"default_branch": null, "sections": {}}, "error": null}),
    );
}

#[test]
fn project_config_write_snapshot() {
    let source = "agent_exit { default_branch \"trunk\"; }\nmerge_queue { merge \"ff\"; }";
    let wire = json!({
        "root": "/work/repo", "source": source,
        "config": {"default_branch": "trunk", "sections": {
            "merge_queue": {"name": "merge_queue", "arguments": [], "properties": {}, "children": [
                {"name": "merge", "arguments": ["ff"], "properties": {}, "children": []}
            ]}
        }},
        "error": null
    });
    assert_project_snapshot(
        wire.clone(),
        Snapshot {
            root: "/work/repo".into(),
            source: Some(source.into()),
            config: ProjectConfig {
                default_branch: Some("trunk".into()),
                sections: [(
                    "merge_queue".into(),
                    Node {
                        children: vec![node("merge", vec![json!("ff")])],
                        ..node("merge_queue", vec![])
                    },
                )]
                .into(),
            },
            error: None,
        },
        wire,
    );
    assert_project_snapshot(
        json!({"root": "/work/repo", "source": "", "config": {"default_branch": "main"}, "error": null}),
        Snapshot {
            root: "/work/repo".into(),
            source: Some(String::new()),
            config: ProjectConfig::default(),
            error: None,
        },
        json!({"root": "/work/repo", "source": "", "config": {"default_branch": "main", "sections": {}}, "error": null}),
    );
}

#[test]
fn switch_replies_preserve_their_tags() {
    for (wire, expected) in [
        (json!("Pending"), ClientReply::Pending),
        (json!("Ready"), ClientReply::Ready),
        (json!("Complete"), ClientReply::Complete),
        (
            json!({
                "Inventory": {
                    "current_machine": "Local", "current_server_only": false,
                    "entries": [{
                        "destination": {"Remote": "dev"}, "name": null,
                        "status": "Offline", "current": false, "saved": false
                    }]
                }
            }),
            ClientReply::Inventory(Inventory {
                current_machine: Destination::Local,
                entries: vec![Entry {
                    destination: Destination::Remote("dev".into()),
                    name: None,
                    status: "Offline".into(),
                    current: false,
                    saved: false,
                }],
                bookmarks: Vec::new(),
                current_server_only: false,
                supports_remote_session_listing: false,
                supports_reserved_local_bookmark: false,
            }),
        ),
    ] {
        let decoded: ClientReply = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(decoded, expected);
        assert_eq!(serde_json::to_value(decoded).unwrap(), wire);
    }
    for malformed in [
        json!({"current_machine": "Local", "entries": [], "current_server_only": false}),
        json!({"Inventory": []}),
        json!("ready"),
    ] {
        assert!(serde_json::from_value::<ClientReply>(malformed).is_err());
    }
}

#[test]
fn inventory_replies_are_bare_and_default_the_older_flag() {
    let fallback = json!({
        "current_machine": "CurrentServer", "current_server_only": true,
        "entries": [{
            "destination": "CurrentServer", "name": "main",
            "status": "Current session", "current": true, "saved": false
        }]
    });
    let decoded: Inventory = serde_json::from_value(fallback.clone()).unwrap();
    assert_eq!(
        decoded,
        Inventory {
            current_machine: Destination::CurrentServer,
            entries: vec![Entry {
                destination: Destination::CurrentServer,
                name: Some("main".into()),
                status: "Current session".into(),
                current: true,
                saved: false,
            }],
            bookmarks: Vec::new(),
            current_server_only: true,
            supports_remote_session_listing: false,
            supports_reserved_local_bookmark: false,
        }
    );
    assert_eq!(serde_json::to_value(decoded).unwrap(), fallback);

    let decoded: Inventory = serde_json::from_value(json!({
        "current_machine": "Local", "entries": []
    }))
    .unwrap();
    assert_eq!(
        decoded,
        Inventory {
            current_machine: Destination::Local,
            entries: vec![],
            bookmarks: Vec::new(),
            current_server_only: false,
            supports_remote_session_listing: false,
            supports_reserved_local_bookmark: false,
        }
    );
    assert_eq!(
        serde_json::to_value(decoded).unwrap(),
        json!({
            "current_machine": "Local", "entries": [], "current_server_only": false
        })
    );
    assert!(serde_json::from_value::<Inventory>(json!({"Inventory": fallback})).is_err());
}

mod launch_replies;

#[test]
fn shared_sdk_selects_every_scoped_launch_reply() {
    launch_replies::check_shared_sdk_launch_replies();
}

#[test]
fn shared_sdk_exposes_protocol_owned_reply_record() {
    use yinz_plugin_protocol::{
        decode_typed_reply, encode_typed_reply, FocusedPaneInfo, TypedReply,
    };
    use yinz_types::{data::PaneId, internal_ids::TerminalId};
    let expected = TypedReply::FocusedPaneInfo(FocusedPaneInfo {
        tab_id: 42,
        pane_id: PaneId::Terminal(TerminalId::new(17)),
    });
    let literal = json!({"tab_id":42,"pane_id":{"Terminal":17}});
    assert_eq!(
        decode_typed_reply(&CommandType::GetFocusedPaneInfo, literal.clone()).unwrap(),
        expected
    );
    assert_eq!(
        encode_typed_reply(&CommandType::GetFocusedPaneInfo, expected).unwrap(),
        literal
    );
}
