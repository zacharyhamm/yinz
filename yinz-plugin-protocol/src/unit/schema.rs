use crate::{
    command_validation_tests as fixtures, decode_event, encode_event,
    event_tests::{action_events, changed, direct_event, projected_actions, DIRECT},
    schema, v1,
};
use jsonschema::{Draft, JSONSchema};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    sync::LazyLock,
};
use strum::IntoEnumIterator;
use yinz_types::{
    compact_bytes::MARKER,
    data::{Event, EventType, InputMode, ModeInfo, PaneId},
    input::actions::Action,
    plugin_data::DataValue,
};

#[path = "schema/commands.rs"]
mod commands;
#[path = "schema/docs.rs"]
mod docs;
#[path = "schema/inventory.rs"]
mod inventory;
#[path = "schema/replies.rs"]
pub(crate) mod replies;

const GUIDE: &str = include_str!("../../../docs/PLUGIN_PROTOCOL.md");

const HOST: &str = include_str!("v1/host.json");
const RUNNER: &str = include_str!("v1/runner.json");

fn samples(source: &str) -> Vec<Value> {
    serde_json::from_str(source).unwrap()
}

#[test]
fn plugin_schema_is_current() {
    schema::generate(true).unwrap();
}

#[test]
fn plugin_schema_is_deterministic_and_check_is_read_only() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("missing/schema.json");
    let guide = tmp.path().join("PLUGIN_PROTOCOL.md");
    fs::write(&guide, GUIDE).unwrap();
    let stale = || {
        let error = schema::update(&path, &guide, true).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("cargo x plugin-schema") && message.contains(path.to_str().unwrap()),
            "{message}"
        );
    };
    stale();
    assert!(!path.parent().unwrap().exists());
    let bytes = schema::render(&schema::document().unwrap()).unwrap();
    assert_eq!(bytes, schema::render(&schema::document().unwrap()).unwrap());
    assert!(bytes.ends_with(b"}\n"));
    let mut sorted: Value = serde_json::from_slice(&bytes).unwrap();
    sorted.sort_all_objects();
    assert_eq!(
        serde_json::to_vec_pretty(&sorted).unwrap(),
        &bytes[..bytes.len() - 1]
    );
    for _ in 0..2 {
        schema::update(&path, &guide, false).unwrap();
        assert_eq!(fs::read(&path).unwrap(), bytes);
        schema::update(&path, &guide, true).unwrap();
    }
    for drift in [
        bytes[..bytes.len() - 1].to_vec(),
        String::from_utf8(bytes.clone())
            .unwrap()
            .replace("\"pattern\": {", "\"old_pattern\": {")
            .into_bytes(),
    ] {
        fs::write(&path, &drift).unwrap();
        stale();
        assert_eq!(fs::read(&path).unwrap(), drift);
    }
}

static DOCUMENT: LazyLock<Value> = LazyLock::new(|| {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../docs/schema/plugin-protocol-v1.schema.json"
    );
    let bytes = fs::read(path).expect("run cargo x plugin-schema");
    serde_json::from_slice(&bytes).unwrap()
});

fn compile(document: &Value) -> JSONSchema {
    JSONSchema::options()
        .with_draft(Draft::Draft7)
        .compile(document)
        .unwrap()
}

fn definition(name: &str) -> JSONSchema {
    compile(&json!({"$ref":format!("#/definitions/{name}"), "definitions":DOCUMENT["definitions"]}))
}

static ROOT: LazyLock<JSONSchema> = LazyLock::new(|| compile(&DOCUMENT));
static HOST_SCHEMA: LazyLock<JSONSchema> = LazyLock::new(|| definition("HostMessage"));
static RUNNER_SCHEMA: LazyLock<JSONSchema> = LazyLock::new(|| definition("RunnerMessage"));
static EVENT: LazyLock<JSONSchema> = LazyLock::new(|| definition("Event"));

#[track_caller]
fn check(validator: &JSONSchema, sample: &Value, expected: bool, label: &str) {
    if validator.is_valid(sample) != expected {
        let error = validator
            .validate(sample)
            .err()
            .and_then(|mut e| e.next())
            .map(|e| format!("{} at {}", e, e.instance_path));
        panic!("{label}: expected valid={expected}, error={error:?}, sample={sample}");
    }
}

#[track_caller]
fn message(sample: &Value, host: bool, expected: bool, label: &str) {
    check(&ROOT, sample, expected, label);
    check(
        if host { &HOST_SCHEMA } else { &RUNNER_SCHEMA },
        sample,
        expected,
        label,
    );
}

#[track_caller]
fn event(sample: &Value, expected: bool) {
    check(&EVENT, sample, expected, "bare event");
    let delivery = v1::Event {
        event: sample.clone(),
    };
    for operation in [
        v1::Operation::Update(delivery.clone()),
        v1::Operation::Event(delivery),
    ] {
        let call = v1::HostMessage::Call(v1::Call {
            exchange_id: 1,
            generation: 1,
            actor: None,
            entry: v1::Entry::Enter,
            group: v1::Group::Start,
            operation,
        });
        message(&json!(call), true, expected, "Call delivery");
    }
}

#[track_caller]
fn roundtrip(value: &Event) -> Value {
    let wire = encode_event(value).unwrap();
    event(&wire, true);
    assert_eq!(
        encode_event(&decode_event(wire.clone()).unwrap()).unwrap(),
        wire
    );
    wire
}

fn replace(sample: &Value, path: &str, replacement: Value) -> Value {
    let mut copy = sample.clone();
    let field = copy
        .pointer_mut(path)
        .unwrap_or_else(|| panic!("missing {path}"));
    assert_ne!(*field, replacement, "no mutation at {path}");
    *field = replacement;
    copy
}

fn tags(name: &str) -> BTreeSet<String> {
    let mut tags = BTreeSet::new();
    for branch in DOCUMENT["definitions"][name]["oneOf"].as_array().unwrap() {
        let names = if let Some(properties) = branch["properties"].as_object() {
            assert_eq!(properties.len(), 1);
            assert_eq!(branch["additionalProperties"], false);
            let (tag, payload) = properties.iter().next().unwrap();
            assert_eq!(branch["required"], json!([tag]));
            assert!(payload.as_object().is_some_and(|p| !p.is_empty()), "{tag}");
            vec![json!(tag)]
        } else if let Some(single) = branch.get("const") {
            vec![single.clone()]
        } else {
            branch["enum"].as_array().unwrap().clone()
        };
        for tag in names {
            assert!(tags.insert(tag.as_str().unwrap().to_owned()), "{tag}");
        }
    }
    tags
}

#[test]
fn plugin_schema_inventory_and_message_goldens() {
    fn references(value: &Value) {
        match value {
            Value::Object(map) => {
                if let Some(reference) = map.get("$ref") {
                    let path = reference.as_str().unwrap().strip_prefix('#').unwrap();
                    assert!(
                        path.starts_with("/definitions/") && DOCUMENT.pointer(path).is_some(),
                        "{path}"
                    );
                }
                map.values().for_each(references);
            },
            Value::Array(items) => items.iter().for_each(references),
            _ => {},
        }
    }
    references(&DOCUMENT);
    let variants = tags("Event");
    assert_eq!(variants.len(), 66);
    assert_eq!(
        variants,
        EventType::iter()
            .map(|t| json!(t).as_str().unwrap().to_owned())
            .collect()
    );
    for unit in [
        "SystemClipboardFailure",
        "InputReceived",
        "ConfigWasWrittenToDisk",
        "BeforeClose",
    ] {
        event(&json!(unit), true);
        event(&json!({unit:null}), false);
    }
    let mut operations = BTreeSet::new();
    for (host, source, count) in [(true, HOST, 25), (false, RUNNER, 22)] {
        let samples = samples(source);
        assert_eq!(samples.len(), count);
        for (index, sample) in samples.iter().enumerate() {
            let label = format!("host={host} fixture {index}");
            message(sample, host, true, &label);
            check(
                if host { &RUNNER_SCHEMA } else { &HOST_SCHEMA },
                sample,
                false,
                &label,
            );
            if let Some(op) = sample.pointer("/Call/operation") {
                operations.insert(
                    op.as_str()
                        .unwrap_or_else(|| op.as_object().unwrap().keys().next().unwrap())
                        .to_owned(),
                );
            }
        }
    }
    assert_eq!(operations.len(), 16);
    assert_eq!(operations, tags("Operation"));
}

#[test]
fn plugin_schema_host_omissions() {
    let host = samples(HOST);
    let runner = samples(RUNNER);
    let normalize = |raw: Value, expected: &Value| {
        message(&raw, true, false, "explicit default");
        let parsed: v1::HostMessage = serde_json::from_value(raw).unwrap();
        assert_eq!(json!(parsed), *expected);
        message(expected, true, true, "normalized");
    };
    let load = &host[3];
    for key in ["entry", "group"] {
        assert!(load["Call"].get(key).is_none());
    }
    for fields in [
        json!({"entry":"enter"}),
        json!({"group":"start"}),
        json!({"entry":"enter","group":"start"}),
    ] {
        let mut raw = load.clone();
        raw["Call"]
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        normalize(raw, load);
    }
    for i in [5, 12] {
        assert_eq!(host[i]["Call"]["entry"], "restore");
        assert_eq!(host[i]["Call"]["group"], "continue");
        for key in ["entry", "group"] {
            let mut single = host[i].clone();
            single["Call"].as_object_mut().unwrap().remove(key).unwrap();
            let parsed: v1::HostMessage = serde_json::from_value(single.clone()).unwrap();
            assert_eq!(json!(parsed), single);
            message(&single, true, true, key);
        }
    }
    let mut hello = host[0].clone();
    assert!(hello["Hello"]["host"].get("extensions").is_none());
    hello["Hello"]["host"]["extensions"] = json!([]);
    normalize(hello, &host[0]);
    for (base, path, key, values) in [
        (load, "/Call", "entry", vec![Value::Null, json!("new")]),
        (load, "/Call", "group", vec![Value::Null, json!("new")]),
        (
            &host[0],
            "/Hello/host",
            "extensions",
            vec![Value::Null, json!("new"), json!([1])],
        ),
        (
            &host[2],
            "/Initialize",
            "entry",
            vec![Value::Null, json!(false)],
        ),
    ] {
        for value in values {
            let mut raw = base.clone();
            raw.pointer_mut(path).unwrap()[key] = value;
            message(&raw, true, false, key);
            assert!(serde_json::from_value::<v1::HostMessage>(raw).is_err());
        }
    }
    message(
        &replace(&runner[0], "/Ready/capabilities", json!([])),
        false,
        true,
        "empty",
    );
    assert_eq!(host[1]["Initialize"]["entry"], "/a");
    assert_eq!(runner[15]["Finished"]["busy"], false);
    assert!(runner[1]["HostCall"].get("actor").is_none());
    assert_eq!(runner[2].pointer("/HostCall/actor"), Some(&Value::Null));
    assert!(runner[3]["HostCall"]["actor"].is_object());
    for key in ["busy", "edit", "worker_init", "error_detail"] {
        let mut raw = runner[4].clone();
        raw["Finished"][key] = Value::Null;
        message(&raw, false, false, key);
    }
    for (base, host, path, key) in [
        (&host[1], true, "/Initialize/server", "session"),
        (&host[1], true, "/Initialize/server", "incarnation"),
        (load, true, "/Call", "actor"),
        (load, true, "/Call/actor", "generation"),
        (&runner[1], false, "/HostCall", "permission_id"),
    ] {
        let mut raw = base.clone();
        raw.pointer_mut(path)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove(key)
            .unwrap();
        message(&raw, host, false, key);
    }
    for (path, invalid) in [
        ("/Call", json!([1, 1, null, "Tick"])),
        ("/Call/actor", json!([1, null])),
        (
            "/Call/actor/generation",
            json!("AAAAAAAA-0000-0000-0000-000000000000"),
        ),
        ("/Call/actor/id", json!(4294967296u64)),
        ("/Call/operation", json!({"Tick":null})),
        ("/Call/operation", json!({"Unknown":{}})),
        ("/Call/operation/Load/configuration", json!({"a":1})),
    ] {
        message(&replace(load, path, invalid), true, false, path);
    }
    let mut extra = load.clone();
    extra["Call"]["extra"] = json!(true);
    message(&extra, true, false, "unknown field");
    let path = "/HostCall/command";
    message(
        &replace(&runner[1], path, json!({MARKER:"%%%"})),
        false,
        false,
        path,
    );
    message(
        &replace(
            &runner[1],
            path,
            json!({"ValidateProjectMatch":{MARKER:"%%%"}}),
        ),
        false,
        true,
        path,
    );
    for (base, path, direction) in [
        (&host[1], "/Initialize/runner", true),
        (&host[22], "/HostReply/reply/Ok", true),
    ] {
        message(
            &replace(base, path, json!({MARKER:"%%%"})),
            direction,
            true,
            path,
        );
    }
}

#[test]
fn plugin_schema_locations_and_results() {
    use yinz_types::input::{
        git_plugin::{GitPlugin, GitRevision},
        plugins::PluginTag,
    };
    let host = samples(HOST);
    let mut init: v1::HostMessage = serde_json::from_value(host[1].clone()).unwrap();
    let revisions = [
        None,
        Some(GitRevision::Branch("main".into())),
        Some(GitRevision::Tag("stable".into())),
        Some(GitRevision::Commit("abc".into())),
    ];
    for location in revisions
        .map(|revision| {
            v1::RunPluginLocation::Git(GitPlugin {
                repo: "./fixture".into(),
                entrypoint: "plugin.scm".into(),
                revision,
            })
        })
        .into_iter()
        .chain([v1::RunPluginLocation::Yinz(PluginTag::new("one"))])
    {
        let v1::HostMessage::Initialize(payload) = &mut init else {
            unreachable!()
        };
        payload.plugin.location = location;
        let wire = json!(init);
        message(&wire, true, true, "location");
        if wire.pointer("/Initialize/plugin/location/Git").is_some() {
            message(
                &replace(
                    &wire,
                    "/Initialize/plugin/location/Git/revision",
                    json!({"branch":"main"}),
                ),
                true,
                false,
                "revision",
            );
        }
    }
    for bad in [
        json!({"Ok":null,"Err":"error"}),
        json!({"Err":false}),
        json!({"Unknown":null}),
    ] {
        message(
            &replace(&host[22], "/HostReply/reply", bad),
            true,
            false,
            "reply tag",
        );
    }
    let plugin = new_tab(
        TiledPaneLayout {
            run: Some(Run::Plugin(Default::default())),
            ..Default::default()
        },
        Default::default(),
    );
    let path = format!("{NEW}/tiled_layout/run");
    let payload = &plugin.pointer(&path).unwrap()["plugin"];
    assert!(payload.is_object());
    event(&replace(&plugin, &path, json!({"Plugin":payload})), false);
}

fn base64_cases(mut test: impl FnMut(&str, bool)) {
    for bad in [
        "_A==", "-A==", " AA==", "AA==\n", "AA", "AAA", "A=AA", "AA=A", "AAAA====", "AAA===",
        "AB==", "AAB=",
    ] {
        test(bad, false);
    }
    for good in [
        "", "AA==", "AAA=", "AAAA", "AAAAAA==", "AAAAAAA=", "++//", "/w==",
    ] {
        test(good, true);
    }
    for (n, c) in "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
        .chars()
        .enumerate()
    {
        test(&format!("A{c}=="), n % 16 == 0);
        test(&format!("AA{c}="), n % 4 == 0);
    }
}

#[test]
fn plugin_schema_encoded_finished() {
    let runner = samples(RUNNER);
    for index in [20, 21] {
        let sample = &runner[index];
        message(sample, false, true, "encoded Finished");
        for (i, key) in [
            "output",
            "diagnostics",
            "worker_init/eval/output",
            "worker_init/eval/diagnostics",
        ]
        .iter()
        .enumerate()
        {
            let path = format!("/Finished/{key}");
            let port = sample.pointer(&path).unwrap();
            if index == 20 && i != 2 {
                assert!(port.is_string());
                continue;
            }
            assert_eq!(*port, json!({"base64_utf8":"AAAAAAAAAAAA"}));
            base64_cases(|s, valid| {
                let raw = replace(sample, &format!("{path}/base64_utf8"), json!(s));
                message(&raw, false, valid, &path);
                if !valid || s == "/w==" {
                    let parsed: v1::Port =
                        serde_json::from_value(raw.pointer(&path).unwrap().clone()).unwrap();
                    assert!(parsed.into_text(32).is_err(), "{s}");
                }
            });
            for invalid in [
                json!({}),
                json!({"base64_utf8":"","other":1}),
                json!({"base64_utf8":false}),
                Value::Null,
                json!([]),
                json!({MARKER:"AA=="}),
            ] {
                message(&replace(sample, &path, invalid), false, false, &path);
            }
            message(
                &replace(sample, &path, json!("AB==")),
                false,
                true,
                "plain text",
            );
        }
    }
    let text: v1::Port = serde_json::from_value(json!({"base64_utf8":"w6k="})).unwrap();
    assert_eq!(text.clone().into_text(2).unwrap(), "é");
    assert!(text.clone().into_text(1).is_err());
    let mut finished = v1::Finished::success(1, v1::Value::Unit);
    finished.busy = Some(false);
    finished.worker_init = Some(v1::WorkerInit {
        phase: v1::Phase::Bind,
        eval: v1::Capture {
            output: v1::Port::Text(String::new()),
            diagnostics: v1::Port::Text(String::new()),
        },
    });
    finished.output = v1::Port::Text("é".into());
    finished.clone().validate_named(v1::PORTS).unwrap();
    finished.output = text;
    assert_eq!(
        finished.validate_named(v1::PORTS).unwrap_err().to_string(),
        "noncanonical named terminal"
    );
}

fn compact(wire: &Value, path: &str) {
    let parts = path
        .split('/')
        .skip(1)
        .map(String::from)
        .collect::<Vec<_>>();
    assert!(crate::is_event_byte_path(&parts));
    assert!(wire.pointer(path).unwrap()[MARKER].is_string());
    for bad in [
        json!({}),
        json!({MARKER:"", "extra":1}),
        json!({MARKER:0}),
        json!({MARKER:"%%%"}),
        json!({MARKER:"AB=="}),
        json!([0, 255]),
        Value::Null,
    ] {
        event(&replace(wire, path, bad), false);
    }
}

#[test]
fn plugin_schema_event_bytes_and_rows() {
    let mut exercised = BTreeSet::new();
    for (slot, path) in DIRECT.into_iter().enumerate() {
        for bytes in [vec![], vec![0, 128, 255]] {
            let value = direct_event(slot, bytes);
            let wire = roundtrip(&value);
            compact(&wire, path);
            exercised.insert(path.to_owned());
            let legacy = json!(value);
            event(&legacy, false);
            assert_eq!(decode_event(legacy).unwrap(), value);
        }
    }
    let wire = roundtrip(&Event::RunCommandResult(
        None,
        vec![0, 255],
        vec![128, 0],
        BTreeMap::new(),
    ));
    base64_cases(|s, valid| {
        event(
            &replace(&wire, "/RunCommandResult/1", json!({MARKER:s})),
            valid,
        )
    });
    let mut swapped = wire.clone();
    swapped["RunCommandResult"]
        .as_array_mut()
        .unwrap()
        .swap(0, 1);
    event(&swapped, false);
    let mut chunk = direct_event(5, vec![0]);
    if let Event::WebRequestStreamChunk { error, .. } = &mut chunk {
        *error = None;
    }
    roundtrip(&chunk);
    let mut value = changed(vec![], vec![0, 255]);
    if let Event::PluginDataChanged {
        rows, truncated, ..
    } = &mut value
    {
        *truncated = false;
        rows.next_cursor = None;
        rows.rows
            .push(vec![DataValue::Real(0.25), DataValue::Bool(true)]);
        rows.rows
            .push(vec![DataValue::Null, DataValue::Int(i64::MIN)]);
    }
    let wire = roundtrip(&value);
    for path in [
        "/PluginDataChanged/rows/rows/0/0/Blob",
        "/PluginDataChanged/rows/rows/1/1/Blob",
    ] {
        compact(&wire, path);
        exercised.insert(path.replace("/0/0/", "/*/*/").replace("/1/1/", "/*/*/"));
    }
    let slots = crate::positions::event_paths();
    assert_eq!(slots.len(), exercised.len());
    assert_eq!(exercised, slots.into_iter().collect());
    for (path, bad) in [
        ("rows", json!({})),
        ("rows/0", json!([null])),
        ("rows/1/0", json!({"Int":"3"})),
        ("rows/3/0", json!({"Null":null})),
        ("columns", json!([1])),
        ("next_cursor", json!(false)),
        ("truncated", json!("true")),
    ] {
        event(
            &replace(&wire, &format!("/PluginDataChanged/rows/{path}"), bad),
            false,
        );
    }
    let rows = &wire["PluginDataChanged"]["rows"];
    let legacy = replace(
        &wire,
        "/PluginDataChanged/rows",
        json!([rows["columns"], rows["rows"], true, null]),
    );
    event(&legacy, false);
    assert_eq!(decode_event(legacy).unwrap(), value);
    if let Event::PluginDataChanged { rows, .. } = &mut value {
        rows.rows[0][1] = DataValue::Real(f64::NAN);
    }
    for value in [
        value,
        Event::Timer(yinz_types::units::FractionalSeconds::new(f64::INFINITY)),
    ] {
        let output = encode_event(&value).unwrap();
        event(&output, true);
        assert!(decode_event(output).is_err());
    }
}

#[test]
fn plugin_schema_event_keys_and_actions() {
    use yinz_types::{
        data::{PaneContents, StyledText},
        internal_ids::SessionName,
    };
    roundtrip(&Event::PaneRenderReport(Default::default()));
    let report = Event::PaneRenderReport(
        ["terminal_7", "plugin_7", "plugin_0", "terminal_4294967295"]
            .into_iter()
            .map(|s| {
                (
                    s.parse().unwrap(),
                    PaneContents {
                        viewport: vec![s.into()],
                        ..Default::default()
                    },
                )
            })
            .collect(),
    );
    let wire = roundtrip(&report);
    for key in [
        "7",
        "terminal_07",
        "plugin_+7",
        "plugin_-1",
        "terminal_4294967296",
        "plugin_1\n",
        "other_3",
    ] {
        let mut bad = wire.clone();
        bad["PaneRenderReport"][key] = json!(PaneContents::default());
        event(&bad, false);
    }
    event(
        &replace(&wire, "/PaneRenderReport/plugin_7/viewport", json!([7])),
        false,
    );
    let hints = roundtrip(&Event::HintText([(0, StyledText::default())].into()));
    for key in ["00", "-1", "1\n", "18446744073709551616"] {
        event(&json!({"HintText":{key:hints["HintText"]["0"]}}), false);
    }
    for bad in [
        json!({"NewEvent":true}),
        json!({"Visible":true,"Timer":0}),
        json!({"CustomMessage":["a"]}),
        json!({"ActivePaneScroll":[0,1,2]}),
    ] {
        event(&bad, false);
    }
    let pane = PaneId::from_legacy(7, true);
    let closed = roundtrip(&Event::PaneClosed(pane));
    assert_eq!(closed["PaneClosed"], json!({"Plugin":7}));
    event(&json!({"PaneClosed":[7,true]}), false);
    let switch = action(Action::SwitchSession {
        name: SessionName::new("test"),
        tab_position: None,
        pane_id: Some(pane),
        layout: None,
        cwd: None,
    });
    assert_eq!(
        switch["ActionComplete"][0]["SwitchSession"]["pane_id"],
        json!([7, true])
    );
    event(
        &replace(
            &switch,
            "/ActionComplete/0/SwitchSession/pane_id",
            json!(pane),
        ),
        false,
    );
    let input = Action::SearchInput {
        input: vec![0, 128, 255],
    };
    for (a, suffix) in [
        (input.clone(), ""),
        (
            Action::SkipConfirm {
                action: Box::new(input),
            },
            "/SkipConfirm/action",
        ),
    ] {
        let keys = vec![(
            InputMode::Normal,
            vec![("a".parse().unwrap(), vec![a.clone()])],
        )];
        for (value, prefix) in [
            (
                Event::UserAction(a.clone(), fixtures::ATTACHED, None, None),
                "/UserAction/0",
            ),
            (
                Event::ActionComplete(a.clone(), None, Default::default()),
                "/ActionComplete/0",
            ),
            (
                Event::InitialKeybinds(keys.clone()),
                "/InitialKeybinds/0/1/0/1/0",
            ),
            (
                Event::ModeUpdate(ModeInfo {
                    keybinds: keys,
                    ..Default::default()
                }),
                "/ModeUpdate/keybinds/0/1/0/1/0",
            ),
        ] {
            let wire = roundtrip(&value);
            let path = format!("{prefix}{suffix}/SearchInput/input");
            assert_eq!(wire.pointer(&path), Some(&json!([0, 128, 255])));
            if let Some(id) = wire.pointer("/UserAction/1") {
                assert_eq!(id, 7);
                event(&replace(&wire, "/UserAction/1", json!([7, null])), false);
            }
            for bad in [json!({MARKER:"AA=="}), json!([256]), json!([-1])] {
                event(&replace(&wire, &path, bad), false);
            }
        }
    }
}

#[test]
fn actions_without_their_swap_layouts_match_the_schema() {
    for (action, _) in projected_actions() {
        for value in action_events(&action) {
            event(&encode_event(&value).unwrap(), true);
        }
    }
}

fn action(value: Action) -> Value {
    roundtrip(&Event::ActionComplete(value, None, Default::default()))
}

use yinz_types::{
    agent::{AgentWaitReason, SpawnedAgent},
    data::{PaneInfo, PaneManifest, SessionInfo, WarpedPane},
    input::layout::{FloatingPaneLayout, LayoutConstraint, Run, TiledPaneLayout},
    internal_ids::{HostId, PluginId, TabId, TabPosition, TerminalId},
    pane_tabs::{PaneTabDescriptor, PaneTabInfo, PaneTabsId, PaneTabsInfo, PaneTabsLayout},
    tab_bar::TabGroupInfo,
};

fn manifest(panes: Vec<PaneInfo>) -> PaneManifest {
    PaneManifest {
        panes: [(TabPosition::new(0), panes)].into(),
    }
}

fn tabs() -> PaneTabsInfo {
    let tab = PaneTabInfo {
        descriptor: PaneTabDescriptor {
            metadata: Default::default(),
            label: "one".into(),
            location: "yinz:one".into(),
            configuration: Default::default(),
            initial_cwd: None,
        },
        plugin_id: None,
        terminal_id: None,
        state: Default::default(),
    };
    PaneTabsInfo {
        overlay_group: false,
        id: PaneTabsId(1),
        pane_id: PaneId::default(),
        tabs: vec![tab],
        active: 0,
        bar_focused: vec![],
    }
}

fn new_tab(tiled: TiledPaneLayout, floating: FloatingPaneLayout) -> Value {
    action(Action::NewTab {
        layout_source: None,
        unresolved_layout_dir: None,
        tiled_layout: Some(tiled),
        floating_layouts: vec![floating],
        swap_tiled_layouts: Some(vec![(
            [(LayoutConstraint::NoConstraint, TiledPaneLayout::default())].into(),
            None,
        )]),
        swap_floating_layouts: Some(vec![(Default::default(), None)]),
        tab_name: None,
        should_change_focus_to_new_tab: false,
        cwd: None,
        initial_panes: None,
        first_pane_unblock_condition: None,
    })
}

fn adopt(payload: WarpedPane) -> Value {
    action(Action::AdoptPane {
        payload: Box::new(payload),
        placement: Default::default(),
    })
}

// Validate mutations before the reader has a chance to normalize them.
#[track_caller]
fn compatible(raw: Value, canonical: &Value) {
    event(&raw, false);
    let decoded = decode_event(raw).unwrap();
    assert_eq!(roundtrip(&decoded), *canonical);
}

fn insert(wire: &Value, path: &str, value: Value) -> Value {
    let mut raw = wire.clone();
    let (parent, key) = path.rsplit_once('/').unwrap();
    let object = raw.pointer_mut(parent).unwrap().as_object_mut().unwrap();
    assert!(object.insert(key.to_owned(), value).is_none(), "{path}");
    raw
}

fn omitted(empty: &Value, full: &Value, prefix: &str, cases: &[(&str, Value)]) {
    for (suffix, skipped) in cases {
        let path = format!("{prefix}/{suffix}");
        assert!(empty.pointer(&path).is_none(), "{path}");
        assert!(
            full.pointer(&path)
                .is_some_and(|v| !v.is_null() && v != skipped),
            "{path}"
        );
        compatible(insert(empty, &path, skipped.clone()), empty);
        event(&replace(full, &path, json!(-1.25)), false);
        if !skipped.is_null() {
            event(&replace(full, &path, Value::Null), false);
        }
    }
}

fn metadata_site(empty: &Value, full: &Value, path: &str, expected: &Value, required: bool) {
    assert_eq!(full.pointer(path), Some(expected));
    if required {
        let mut raw = empty.clone();
        let (parent, key) = path.rsplit_once('/').unwrap();
        assert_eq!(
            raw.pointer_mut(parent)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove(key),
            Some(json!({}))
        );
        compatible(raw, empty);
    } else {
        compatible(insert(empty, path, json!({})), empty);
    }
    for bad in [
        Value::Null,
        json!(false),
        json!(7),
        json!("map"),
        json!([]),
        json!([1]),
    ] {
        let raw = replace(full, path, bad);
        event(&raw, false);
        assert!(decode_event(raw).is_err(), "{path}");
    }
}

const NEW: &str = "/ActionComplete/0/NewTab";
const ADOPT: &str = "/ActionComplete/0/AdoptPane/payload";

#[test]
fn plugin_schema_pane_metadata() {
    for expected in [
        json!({"one":null}),
        json!({"null":null,"flag":true,"number":7,"name":"abc","list":[1,null],"nested":{"key":false},"opaque":{MARKER:"%%%"}}),
    ] {
        let metadata: BTreeMap<String, Value> = serde_json::from_value(expected.clone()).unwrap();
        let panes = manifest(vec![
            PaneInfo::default(),
            PaneInfo {
                metadata: metadata.clone(),
                ..Default::default()
            },
        ]);
        for (value, prefix) in [
            (Event::PaneUpdate(panes.clone()), "/PaneUpdate/panes/0"),
            (
                Event::SessionUpdate(
                    vec![SessionInfo {
                        panes,
                        ..Default::default()
                    }],
                    vec![],
                ),
                "/SessionUpdate/0/0/panes/panes/0",
            ),
        ] {
            let wire = roundtrip(&value);
            assert_eq!(
                wire.pointer(&format!("{prefix}/0/metadata")),
                Some(&json!({}))
            );
            let empty = replace(&wire, &format!("{prefix}/1/metadata"), json!({}));
            event(&empty, true);
            metadata_site(
                &empty,
                &wire,
                &format!("{prefix}/1/metadata"),
                &expected,
                true,
            );
            let mut missing = wire.clone();
            missing
                .pointer_mut(&format!("{prefix}/0"))
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove("metadata")
                .unwrap();
            compatible(missing, &wire);
        }
        let mut group = tabs();
        let mut second = group.tabs[0].clone();
        second.descriptor.metadata = metadata.clone();
        group.tabs.push(second);
        let wire = roundtrip(&Event::PaneTabsUpdate(vec![group]));
        let path = "/PaneTabsUpdate/0/tabs/1/descriptor/metadata";
        let mut empty = wire.clone();
        empty["PaneTabsUpdate"][0]["tabs"][1] = wire["PaneTabsUpdate"][0]["tabs"][0].clone();
        event(&empty, true);
        metadata_site(&empty, &wire, path, &expected, false);
        compatible(
            insert(
                &wire,
                "/PaneTabsUpdate/0/tabs/0/descriptor/metadata",
                json!({}),
            ),
            &wire,
        );
        let empty = new_tab(Default::default(), Default::default());
        let full = new_tab(
            TiledPaneLayout {
                metadata: metadata.clone(),
                ..Default::default()
            },
            FloatingPaneLayout {
                metadata: metadata.clone(),
                ..Default::default()
            },
        );
        for site in ["tiled_layout", "floating_layouts/0"] {
            metadata_site(
                &empty,
                &full,
                &format!("{NEW}/{site}/metadata"),
                &expected,
                false,
            );
        }
        metadata_site(
            &adopt(Default::default()),
            &adopt(WarpedPane {
                metadata,
                ..Default::default()
            }),
            &format!("{ADOPT}/metadata"),
            &expected,
            false,
        );
    }
}

fn tab_group() -> TabGroupInfo {
    TabGroupInfo {
        id: 1,
        name: "group".into(),
    }
}

#[test]
fn plugin_schema_event_omissions() {
    use yinz_types::{
        agent::theme::AgentThemeMapping,
        data::{ContextMenuContext, ContextMenuItem, TabInfo},
        multiplayer::ColorSlot,
        style::{ApplicationBaseline, HostTerminalThemeMode},
    };
    let mut group = tabs();
    let empty = roundtrip(&Event::PaneTabsUpdate(vec![group.clone()]));
    group.overlay_group = true;
    group.tabs[0].terminal_id = Some(TerminalId::new(0));
    group.tabs[0].descriptor.initial_cwd = Some("/work".into());
    group.tabs[0]
        .descriptor
        .configuration
        .insert("key".into(), "value".into());
    let full = roundtrip(&Event::PaneTabsUpdate(vec![group]));
    omitted(
        &empty,
        &full,
        "/PaneTabsUpdate/0",
        &[
            ("overlay_group", json!(false)),
            ("tabs/0/terminal_id", Value::Null),
            ("tabs/0/descriptor/initial_cwd", Value::Null),
        ],
    );
    assert_eq!(
        empty.pointer("/PaneTabsUpdate/0/tabs/0/descriptor/configuration"),
        Some(&json!({}))
    );
    let mut missing = empty.clone();
    assert_eq!(
        missing["PaneTabsUpdate"][0]["tabs"][0]
            .as_object_mut()
            .unwrap()
            .remove("plugin_id"),
        Some(Value::Null)
    );
    event(&missing, false);
    let empty = roundtrip(&Event::TabUpdate(vec![TabInfo::default()]));
    let full = roundtrip(&Event::TabUpdate(vec![TabInfo {
        group: Some(tab_group()),
        title: Some(yinz_types::tab_bar::TabTitle::of("work".into())),
        focus_history_rank: Some(0),
        other_focused_client_slots: vec![ColorSlot::new(1), None, ColorSlot::new(10)],
        other_focused_clients: vec![fixtures::CLIENT],
        incarnation: Some("tab-lifetime".into()),
        ..Default::default()
    }]));
    omitted(
        &empty,
        &full,
        "/TabUpdate/0",
        &[
            ("group", Value::Null),
            ("title", Value::Null),
            ("focus_history_rank", Value::Null),
            ("other_focused_client_slots", json!([])),
            ("incarnation", Value::Null),
        ],
    );
    assert_eq!(empty["TabUpdate"][0]["other_focused_clients"], json!([]));
    assert_eq!(
        full["TabUpdate"][0]["other_focused_client_slots"],
        json!([1, null, 10])
    );
    for n in [0, 11] {
        event(
            &replace(&full, "/TabUpdate/0/other_focused_client_slots/0", json!(n)),
            false,
        );
    }
    let empty = roundtrip(&Event::ModeUpdate(ModeInfo::default()));
    let mut mode = ModeInfo {
        max_agent_width: Some(0),
        tab_groups: Some(false),
        over_ssh: Some(false),
        over_quic: Some(false),
        predictive_echo: Some(false),
        ..Default::default()
    };
    mode.style.application = ApplicationBaseline::fallback(HostTerminalThemeMode::Light);
    mode.style.agent_theme_mapping = AgentThemeMapping::Off;
    mode.style.terminal = Some(mode.style.application.theme);
    let full = roundtrip(&Event::ModeUpdate(mode));
    omitted(
        &empty,
        &full,
        "/ModeUpdate",
        &[
            ("max_agent_width", Value::Null),
            ("tab_groups", Value::Null),
            ("over_ssh", Value::Null),
            ("over_quic", Value::Null),
            ("predictive_echo", Value::Null),
            ("style/terminal", Value::Null),
        ],
    );
    for key in ["application", "agent_theme_mapping"] {
        event(
            &insert(&full, &format!("/ModeUpdate/style/{key}"), json!({})),
            false,
        );
    }
    let mut context = ContextMenuContext {
        items: vec![ContextMenuItem {
            actions: vec![Action::Quit],
            ..Default::default()
        }],
        ..Default::default()
    };
    let empty = roundtrip(&Event::ContextMenuRequested(Box::new(context.clone())));
    context.pane_ref = Some("session:terminal_1".into());
    let full = roundtrip(&Event::ContextMenuRequested(Box::new(context)));
    omitted(
        &empty,
        &full,
        "/ContextMenuRequested",
        &[("pane_ref", Value::Null)],
    );
    event(
        &insert(
            &full,
            "/ContextMenuRequested/items/0/actions",
            json!(["Quit"]),
        ),
        false,
    );
    pane_omissions();
    layout_omissions();
    tracking_omissions();
}

fn pane_omissions() {
    use yinz_types::{
        data::PluginInfo,
        multipane::{MultipaneDirection, MultipaneId, MultipaneInfo, MultipaneSplit},
        position::CellCoordinates,
        program_status::ProgramStatusRecord,
    };
    let mut pane = PaneInfo::default();
    pane.process.agent = Some(fixtures::tracking().agent);
    let encode = |pane: &PaneInfo| roundtrip(&Event::PaneUpdate(manifest(vec![pane.clone()])));
    let empty = encode(&pane);
    pane.pane_tabs = Some(tabs());
    pane.multipane = Some(MultipaneInfo {
        id: MultipaneId(2),
        children: [PaneId::default(), PaneId::from_legacy(2, true)],
        x: 0,
        y: 0,
        rows: 3,
        columns: 4,
        split: MultipaneSplit {
            direction: MultipaneDirection::LeftRight,
            ratio: 5000,
        },
    });
    pane.display_title = Some(String::new());
    pane.geometry.cursor = Some(CellCoordinates::default());
    pane.process.process_serial = Some(9);
    pane.process.last_agent_session_id = Some("id".into());
    pane.process.last_hook_at_ms = Some(0);
    pane.process.agent.as_mut().unwrap().wait_reason = Some(AgentWaitReason::Permission);
    pane.index_in_pane_group.insert(fixtures::CLIENT, 0);
    let full = encode(&pane);
    let prefix = "/PaneUpdate/panes/0/0";
    omitted(
        &empty,
        &full,
        prefix,
        &[
            "pane_tabs",
            "multipane",
            "display_title",
            "process_serial",
            "last_agent_session_id",
            "last_hook_at_ms",
            "agent/wait_reason",
        ]
        .map(|key| (key, Value::Null)),
    );
    let record = full.pointer(prefix).unwrap();
    assert_eq!(record["cursor_coordinates_in_pane"], json!([0, 0]));
    assert_eq!(record["is_plugin"], false);
    assert_eq!(record["id"], 0);
    for (field, bad) in [
        ("id", json!({"Terminal":0})),
        ("index_in_pane_group", json!({"4294967296":1})),
        ("cursor_coordinates_in_pane", json!({"x":0,"y":0})),
    ] {
        event(&replace(&full, &format!("{prefix}/{field}"), bad), false);
    }
    for (records, current) in [(true, false), (false, true), (true, true)] {
        pane.process.program_status.records = if records {
            vec![ProgramStatusRecord::default()]
        } else {
            vec![]
        };
        pane.process.program_status.current = current.then(ProgramStatusRecord::default);
        let status = encode(&pane);
        omitted(
            &full,
            &status,
            prefix,
            &[("program_status", json!({"records":[],"current":null}))],
        );
        if records && current {
            let mut missing_current = status.clone();
            let view = missing_current
                .pointer_mut(&format!("{prefix}/program_status"))
                .unwrap()
                .as_object_mut()
                .unwrap();
            assert!(view["records"][0].is_object());
            assert!(view.remove("current").is_some());
            event(&missing_current, false);
        }
        for invalid in [
            json!({"current":null}),
            json!({"records":[false],"current":null}),
        ] {
            event(
                &replace(&status, &format!("{prefix}/program_status"), invalid),
                false,
            );
        }
    }
    let session = SessionInfo {
        plugins: BTreeMap::from([(PluginId::new(7), PluginInfo::default())]),
        host_id: Some(HostId::new("local")),
        web_peer_instance: Some("instance".into()),
        ..Default::default()
    };
    let wire = roundtrip(&Event::SessionUpdate(
        vec![session],
        vec![("test".into(), std::time::Duration::new(1, 2))],
    ));
    for key in ["host_id", "web_peer_instance"] {
        event(
            &insert(&wire, &format!("/SessionUpdate/0/0/{key}"), json!("local")),
            false,
        );
    }
    let mut leading_zero = wire.clone();
    let plugins = leading_zero["SessionUpdate"][0][0]["plugins"]
        .as_object_mut()
        .unwrap();
    let plugin = plugins.remove("7").unwrap();
    assert!(plugin.is_object());
    assert!(plugins.insert("07".into(), plugin).is_none());
    event(&leading_zero, false);
    for key in ["tab_history", "pane_history"] {
        event(
            &insert(&wire, &format!("/SessionUpdate/0/0/{key}/07"), json!([])),
            false,
        );
    }
    assert_eq!(wire["SessionUpdate"][1][0][1], json!({"secs":1,"nanos":2}));
    event(
        &replace(&wire, "/SessionUpdate/1/0/1/nanos", json!(1000000000)),
        false,
    );
}

fn layout_omissions() {
    use yinz_types::{
        agent::theme::{AgentThemeLaunch, AgentThemeSnapshot, Availability},
        input::command::{OriginatingPlugin, RunCommand, RunCommandAction},
    };
    let mut origin = OriginatingPlugin::new(PluginId::new(1), fixtures::CLIENT, Default::default());
    let mut command = RunCommand {
        command: "/usr/bin/true".into(),
        originating_plugin: Some(origin.clone()),
        ..Default::default()
    };
    let empty = new_tab(
        TiledPaneLayout {
            run: Some(Run::Command(command.clone())),
            ..Default::default()
        },
        Default::default(),
    );
    origin.generation = Some(0);
    command.originating_plugin = Some(origin);
    command.resume_agent = Some(Box::new(yinz_types::input::command::ResumableAgent {
        agent: fixtures::tracking().agent,
        launch_settings: yinz_types::agent::AgentSettings::new(Some("opus"), Some("high")),
    }));
    command.agent_theme = Some(AgentThemeLaunch {
        launch_id: "launch".into(),
        snapshot: AgentThemeSnapshot {
            version: 1,
            provider: "test".into(),
            provider_version: "1".into(),
            theme: "test".into(),
            provenance: vec![],
            availability: Availability::Available,
            definitions: vec![],
            collisions: vec![],
        },
    });
    let group = PaneTabsLayout {
        tabs: vec![tabs().tabs.remove(0).descriptor],
        active: 0,
    };
    let full = new_tab(
        TiledPaneLayout {
            run: Some(Run::Command(command)),
            pane_tabs: Some(group.clone()),
            tab_group: Some(tab_group()),
            group_focused: true,
            ..Default::default()
        },
        FloatingPaneLayout {
            pane_tabs: Some(group),
            exclude_from_sync: Some(true),
            ..Default::default()
        },
    );
    omitted(
        &empty,
        &full,
        NEW,
        &[
            ("tiled_layout/pane_tabs", Value::Null),
            ("floating_layouts/0/pane_tabs", Value::Null),
            ("floating_layouts/0/exclude_from_sync", Value::Null),
            ("tiled_layout/tab_group", Value::Null),
            ("tiled_layout/group_focused", json!(false)),
            ("tiled_layout/run/command/resume_agent", Value::Null),
            ("tiled_layout/run/command/agent_theme", Value::Null),
            (
                "tiled_layout/run/command/originating_plugin/generation",
                Value::Null,
            ),
        ],
    );
    let path = format!("{NEW}/tiled_layout/run/command");
    assert_eq!(full.pointer(&path).unwrap()["command"], "/usr/bin/true");
    event(
        &insert(&full, &format!("{path}/cmd"), json!("reader alias")),
        false,
    );
    let map = format!("{NEW}/swap_tiled_layouts/0/0");
    let layout = full.pointer(&map).unwrap()["NoConstraint"].clone();
    assert!(layout.is_object());
    event(&insert(&full, &format!("{map}/max_panes=1"), layout), false);
    let run = action(Action::Run {
        command: RunCommandAction::default(),
        near_current_pane: false,
        no_focus: false,
    });
    assert!(run.pointer("/ActionComplete/0/Run/command/cmd").is_some());
    event(
        &insert(
            &run,
            "/ActionComplete/0/Run/command/command",
            json!("wrong"),
        ),
        false,
    );
}

fn tracking_omissions() {
    use yinz_types::agent::{
        claude_notifications::Notice,
        tracking::{ClaudeActivity, LifecycleState, WorkerWaits},
    };
    let mut tracking = fixtures::tracking();
    tracking.events.turns[0].payload_loss_sequence = Some(10);
    tracking.launch = Some(SpawnedAgent::default());
    tracking.worker_waits = Some(WorkerWaits {
        parent: tracking.agent.clone(),
        waits: Default::default(),
        wait_reasons: Default::default(),
    });
    let mut claude = ClaudeActivity::default();
    claude.obligations.notices.push(Notice {
        task: "task".into(),
        tool: "run".into(),
        run: "run".into(),
        prompt: "prompt".into(),
        row: "row".into(),
        queued: false,
    });
    tracking.lifecycle = Some(LifecycleState {
        kind: "claude".into(),
        conversation: "test".into(),
        claude,
        input_revision: None,
        ended_turn: None,
        closeout_turn: None,
        claude_prompt_id: None,
        claude_confirmation: None,
        claude_previous_prompt_id: None,
        agy_confirmation: None,
        claude_background: None,
        background_work: None,
        composer: None,
        claude_notifications: Default::default(),
        last_message: None,
    });
    let encode = |tracking| {
        adopt(WarpedPane {
            agent_tracking: Some(tracking),
            terminal_state_warning: Some("warning".into()),
            recovery_output: vec![1],
            ..fixtures::ordinary_pane()
        })
    };
    let empty = encode(tracking.clone());
    tracking.launch_settings = yinz_types::agent::AgentSettings::new(Some("opus"), Some("high"));
    tracking.agent_settings = yinz_types::agent::AgentSettings::new(Some("opus"), Some("low"));
    tracking.launch = Some(SpawnedAgent {
        tab_id: Some(TabId::new(1)),
        created_tab_id: Some(TabId::new(2)),
        requested_branch: Some(String::new()),
        reused: true,
        occupied_by: vec![PaneId::default()],
        ..Default::default()
    });
    tracking
        .worker_waits
        .as_mut()
        .unwrap()
        .wait_reasons
        .insert("worker".into(), AgentWaitReason::Question);
    tracking
        .lifecycle
        .as_mut()
        .unwrap()
        .claude
        .obligations
        .notices[0]
        .queued = true;
    let full = encode(tracking);
    let prefix = format!("{ADOPT}/agent_tracking");
    omitted(
        &empty,
        &full,
        &prefix,
        &[
            ("launch/tab_id", Value::Null),
            ("launch/created_tab_id", Value::Null),
            ("launch/requested_branch", Value::Null),
            ("launch/reused", json!(false)),
            ("launch/occupied_by", json!([])),
            ("worker_waits/wait_reasons", json!({})),
            (
                "lifecycle/claude/obligations/notices/0/queued",
                json!(false),
            ),
        ],
    );
    for field in ["launch/occupied_by/0", "worker_waits/wait_reasons/worker"] {
        event(
            &replace(&full, &format!("{prefix}/{field}"), json!(false)),
            false,
        );
    }
    for field in [
        "terminal_state_warning",
        "recovery_output",
        "agent_tracking/events/turns/0/payload_loss_sequence",
    ] {
        event(&insert(&full, &format!("{ADOPT}/{field}"), json!(1)), false);
    }
}

#[test]
fn plugin_schema_hooks_and_providers() {
    use yinz_types::{
        agent::{provider::AgentProvider, AgentEvent},
        data::HookPayload,
        input::hooks::HookPoint,
        pick::PickResult,
        position::Position,
        project_provider::ProjectProvider,
    };
    let hook = roundtrip(&Event::Hook {
        point: HookPoint::SessionStart,
        payload: HookPayload::SessionStart {
            session_name: "test".into(),
            client_id: fixtures::CLIENT,
        },
    });
    assert_eq!(hook["Hook"]["point"], "session_start");
    event(&replace(&hook, "/Hook/point", json!("SessionStart")), false);
    roundtrip(&Event::Hook {
        point: HookPoint::AgentExit,
        payload: HookPayload::AgentExit([("key".into(), "value".into())].into()),
    });
    let agent = roundtrip(&Event::AgentEvent(AgentEvent {
        raw: "{}".into(),
        ..Default::default()
    }));
    event(&replace(&agent, "/AgentEvent/raw", json!({})), false);
    roundtrip(&Event::AgentProvidersChanged(
        vec![AgentProvider::default()],
    ));
    let declared = roundtrip(&Event::AgentProvidersChanged(vec![AgentProvider {
        skills: Some(Default::default()),
        ..Default::default()
    }]));
    event(
        &replace(
            &declared,
            "/AgentProvidersChanged/0/skills/base",
            json!("other"),
        ),
        false,
    );
    let projects = roundtrip(&Event::ProjectProvidersChanged(vec![ProjectProvider {
        id: "test".into(),
        priority: 0,
        plugin_id: 0,
        generation: 1,
    }]));
    event(
        &replace(
            &projects,
            "/ProjectProvidersChanged/0/generation",
            json!(-1),
        ),
        false,
    );
    for result in [Ok(None), Ok(Some("choice".into())), Err("error".into())] {
        roundtrip(&Event::PickResult(PickResult {
            request_id: "pick".into(),
            result,
        }));
    }
    let scroll = action(Action::ScrollUpAt {
        position: Position::new(-1, 2),
    });
    assert_eq!(
        scroll["ActionComplete"][0]["ScrollUpAt"]["position"],
        json!({"line":-1,"column":2})
    );
}

#[test]
fn postcard_inventory_plugin_schema_command_inventory_and_docs() {
    inventory::inventory();
}

const WALKTHROUGH: &str = include_str!("v1/walkthrough.jsonl");

#[test]
fn documented_frames_match_goldens() {
    let docs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs");
    let mut transcripts = 0;
    for path in fs::read_dir(&docs)
        .unwrap()
        .map(|e| e.unwrap().path())
        .chain([docs.join("../assets/skills/yinz-plugins/SKILL.md")])
    {
        if path.extension().is_none_or(|s| s != "md") {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        for fence in text.split("```").skip(1).step_by(2) {
            let Some((language, body)) = fence.split_once('\n') else {
                continue;
            };
            if language == "jsonl" {
                assert!(path.ends_with("PLUGIN_RUNNERS.md"));
                assert_eq!(body, WALKTHROUGH);
                transcripts += 1;
            } else {
                for candidate in std::iter::once(body).chain(body.lines()) {
                    if let Ok(Value::Object(object)) = serde_json::from_str(candidate) {
                        for name in [
                            "Hello",
                            "Ready",
                            "Initialize",
                            "Call",
                            "HostCall",
                            "HostReply",
                            "Finished",
                        ] {
                            assert!(!object.contains_key(name), "unaccounted {name} in {path:?}");
                        }
                    }
                }
            }
        }
    }
    assert_eq!(transcripts, 1);

    // Project independent #397 variants into a single configured pane session.
    let h = samples(HOST);
    let r = samples(RUNNER);
    assert_eq!(
        h[1]["Initialize"]["runner"],
        json!({"$yinz-bytes":"literal"})
    );
    let mut expected = [
        &h[0], &r[0], &h[1], &r[4], &h[3], &r[1], &h[22], &r[4], &h[21], &r[4], &h[13], &r[5],
    ]
    .map(Clone::clone);
    expected[1]["Ready"]["capabilities"] = json!(["render"]);
    let init = &mut expected[2]["Initialize"];
    init["runner"] = Value::Null;
    init["root"] = json!("/demo");
    init["entry"] = json!("/demo/a");
    init["plugin"]["location"]["File"] = json!("/demo/plugin.kdl");
    for (frame, id) in expected
        .iter_mut()
        .zip([1, 1, 2, 2, 3, 3, 3, 4, 5, 5, 6, 6])
    {
        let body = frame.as_object_mut().unwrap().values_mut().next().unwrap();
        body["exchange_id"] = json!(id);
    }
    for (index, tag) in [(4, "Call"), (5, "HostCall"), (10, "Call")] {
        expected[index][tag]["actor"] = h[21]["Call"]["actor"].clone();
    }
    expected[6]["HostReply"]["next_id"] = json!(4);
    for index in [7, 9, 11] {
        expected[index]["Finished"]["loaded"] = json!(true);
    }
    expected[9]["Finished"]["render_requested"] = json!(true);
    expected[11]["Finished"]["value"]["Ok"]["Frame"] = json!("Plugin 3");
    let actual: Vec<Value> = WALKTHROUGH
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn walkthrough_replays_framed_session() {
    use v1::{HostMessage as H, RunnerMessage as R};
    let mut wire = Vec::new();
    for line in WALKTHROUGH.lines() {
        v1::CODEC.write_payload(&mut wire, line.as_bytes()).unwrap();
    }
    let mut input = wire.as_slice();
    let mut read = |host| {
        let value: Value = v1::CODEC.read_json(&mut input).unwrap();
        message(&value, host, true, "walkthrough");
        value
    };
    let host = |v| serde_json::from_value::<H>(v).unwrap();
    let runner = |v| serde_json::from_value::<R>(v).unwrap();
    let H::Hello(hello) = host(read(true)) else {
        panic!()
    };
    let R::Ready(ready) = runner(read(false)) else {
        panic!()
    };
    let mut session = v1::Session::negotiate(&hello, ready).unwrap();
    let H::Initialize(init) = host(read(true)) else {
        panic!()
    };
    assert!(init.runner.is_null());
    session.initialize(&init).unwrap();
    let R::Finished(mut initialized) = runner(read(false)) else {
        panic!()
    };
    session.finish(&mut initialized).unwrap();
    let H::Call(load) = host(read(true)) else {
        panic!()
    };
    assert!(matches!(&load.operation, v1::Operation::Load(l) if l.initial_render));
    session.call(&load).unwrap();
    let R::HostCall(callback) = runner(read(false)) else {
        panic!()
    };
    assert_eq!(callback.actor, Some(load.actor.clone()));
    check(
        &definition("PluginCommand"),
        &callback.command,
        true,
        "GetPluginIds",
    );
    assert_eq!(callback.command, "GetPluginIds");
    assert!(session.host_call(&callback).unwrap());
    let H::HostReply(mut reply) = host(read(true)) else {
        panic!()
    };
    let selected = definition(&format!(
        "CommandReplies/properties/{}",
        callback.command.as_str().unwrap()
    ));
    check(
        &selected,
        reply.reply.as_ref().unwrap(),
        true,
        "selected reply",
    );
    check(&selected, &Value::Null, false, "wrong unit reply");
    reply.next_id += 1;
    assert!(session.reply(&reply).is_err());
    reply.next_id -= 1;
    session.reply(&reply).unwrap();
    let R::Finished(mut loaded) = runner(read(false)) else {
        panic!()
    };
    assert!(loaded.loaded);
    session.finish(&mut loaded).unwrap();
    let H::Call(tick) = host(read(true)) else {
        panic!()
    };
    assert!(matches!(tick.operation, v1::Operation::Tick));
    session.call(&tick).unwrap();
    let R::Finished(mut dirty) = runner(read(false)) else {
        panic!()
    };
    assert!(dirty.render_requested && dirty.loaded);
    session.finish(&mut dirty).unwrap();
    let H::Call(render) = host(read(true)) else {
        panic!()
    };
    assert!(matches!(render.operation, v1::Operation::Render(_)));
    session.call(&render).unwrap();
    let R::Finished(mut drawn) = runner(read(false)) else {
        panic!()
    };
    assert_eq!(
        drawn.value,
        Ok(v1::Value::Frame(format!("Plugin {}", init.plugin.id)))
    );
    session.finish(&mut drawn).unwrap();
    assert!(input.is_empty() && !session.failed() && !session.is_worker());
    assert_eq!(session.next_id().unwrap(), 7);
    assert!(session.complete_sent(true).is_err());
}
