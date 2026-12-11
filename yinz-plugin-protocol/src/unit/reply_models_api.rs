use serde_json::{json, Number, Value};
use yinz_types::{
    configuration::{
        ActionPropertyValue, ConfigurationSetting, ConfigurationSnapshot, Node, Patch,
    },
    project_config::{ProjectConfig, Snapshot},
    session_destination::{ClientReply, Destination, Entry, Inventory},
};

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
            "help": "Set the pane frame style.", "timing": "Live"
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
        }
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
                current_server_only: false,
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
            current_server_only: true,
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
            current_server_only: false,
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
