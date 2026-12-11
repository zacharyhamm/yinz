use serde_json::{json, Value};
use yinz_plugin_protocol::{
    decode_launch_reply, decode_reply, encode_launch_reply, encode_reply, has_typed_reply,
    is_reply_byte_path, LaunchReply, SuccessReply,
};
use yinz_types::{
    data::CommandType::{self, *},
    internal_ids::{PluginId, TerminalId},
};

#[derive(Clone, Copy)]
enum BareReply {
    NullableTerminal,
    Terminal,
    NullablePlugin,
    Plugin,
}

use BareReply::{NullablePlugin, NullableTerminal, Plugin, Terminal};

const BARE_CASES: &[(CommandType, BareReply)] = &[
    (NewTiledPaneInTab, NullableTerminal),
    (OpenFile, NullableTerminal),
    (OpenFileFloating, NullableTerminal),
    (OpenFileInPlace, NullableTerminal),
    (OpenFileNearPlugin, NullableTerminal),
    (OpenFileFloatingNearPlugin, NullableTerminal),
    (OpenFileInPlaceOfPlugin, NullableTerminal),
    (OpenTerminal, NullableTerminal),
    (OpenTerminalFloating, NullableTerminal),
    (OpenTerminalInPlace, NullableTerminal),
    (OpenTerminalNearPlugin, NullableTerminal),
    (OpenTerminalFloatingNearPlugin, NullableTerminal),
    (OpenTerminalInPlaceOfPlugin, NullableTerminal),
    (OpenTerminalPaneInPlaceOfPaneId, NullableTerminal),
    (OpenEditPaneInPlaceOfPaneId, NullableTerminal),
    (OpenCommandPane, NullableTerminal),
    (OpenCommandPaneFloating, NullableTerminal),
    (OpenCommandPaneOverlay, NullableTerminal),
    (OpenCommandPaneInPlace, NullableTerminal),
    (OpenCommandPaneNearPlugin, NullableTerminal),
    (OpenCommandPaneFloatingNearPlugin, NullableTerminal),
    (OpenCommandPaneInPlaceOfPlugin, NullableTerminal),
    (OpenCommandPaneBackground, NullableTerminal),
    (OpenCommandPaneInPlaceOfPaneId, NullableTerminal),
    (OpenCommandPaneInGitCheckoutNearPlugin, Terminal),
    (OpenPluginPaneFloating, NullablePlugin),
    (OpenPluginPaneInPlaceOfPaneId, Plugin),
];

fn assert_wire(kind: &CommandType, wire: Value, reply: LaunchReply) {
    assert_eq!(
        encode_launch_reply(kind, reply.clone()).unwrap(),
        wire,
        "{kind} writer",
    );
    assert_eq!(
        decode_launch_reply(kind, wire).unwrap(),
        reply,
        "{kind} reader",
    );
}

fn rejects_wire(kind: &CommandType, wire: Value) -> anyhow::Error {
    let error = decode_launch_reply(kind, wire.clone())
        .expect_err(&format!("{kind} reader accepted {wire}"));
    assert!(error.to_string().contains(&kind.to_string()));
    error
}

#[test]
fn bare_launches_pin_the_reply_for_each_selector() {
    for (kind, family) in BARE_CASES {
        for id in [0, 17, u32::MAX] {
            let (wire, reply) = match family {
                NullableTerminal => (
                    json!({"Terminal": id}),
                    LaunchReply::NullableTerminal(Some(TerminalId::new(id))),
                ),
                Terminal => (
                    json!({"Terminal": id}),
                    LaunchReply::Terminal(TerminalId::new(id)),
                ),
                NullablePlugin => (
                    json!({"Plugin": id}),
                    LaunchReply::NullablePlugin(Some(PluginId::new(id))),
                ),
                Plugin => (
                    json!({"Plugin": id}),
                    LaunchReply::Plugin(PluginId::new(id)),
                ),
            };
            assert_wire(kind, wire, reply);
        }
        match family {
            NullableTerminal => assert_wire(kind, json!(null), LaunchReply::NullableTerminal(None)),
            NullablePlugin => assert_wire(kind, json!(null), LaunchReply::NullablePlugin(None)),
            Terminal | Plugin => {
                rejects_wire(kind, json!(null));
            },
        }
    }
}

#[test]
fn bare_launches_reject_wrong_tags_and_malformed_values() {
    for (kind, family) in BARE_CASES {
        let (tag, wrong) = match family {
            NullableTerminal | Terminal => ("Terminal", "Plugin"),
            NullablePlugin | Plugin => ("Plugin", "Terminal"),
        };
        for wire in [
            json!({wrong: 17}),
            json!({}),
            json!({"Terminal": 17, "Plugin": 17}),
            json!({tag: 17, "extra": true}),
            json!({tag: -1}),
            json!({tag: 4294967296_u64}),
            json!({tag: 17.0}),
            json!({tag: "17"}),
            json!({tag: true}),
            json!({tag: null}),
            json!({tag: [17]}),
            json!({tag: {"id": 17}}),
            json!(17),
            json!([17, false]),
            json!([{tag: 17}]),
            json!({"Ok": {tag: 17}}),
            json!({"Err": "failed to launch"}),
            json!({"pane_id": {tag: 17}, "branch": null, "cwd": null}),
            json!({"pane_id": {tag: 17}, "session_id": null, "command": ["agent"]}),
        ] {
            rejects_wire(kind, wire);
        }
    }
}

#[test]
fn spawn_agent_pins_independently_nullable_fields() {
    for (branch, cwd, wire) in [
        (
            Some("dev"),
            Some("/repo"),
            json!({"pane_id": {"Terminal": 7}, "branch": "dev", "cwd": "/repo"}),
        ),
        (
            None,
            None,
            json!({"pane_id": {"Terminal": 7}, "branch": null, "cwd": null}),
        ),
        (
            None,
            Some("/detached"),
            json!({"pane_id": {"Terminal": 7}, "branch": null, "cwd": "/detached"}),
        ),
        (
            Some("dev"),
            None,
            json!({"pane_id": {"Terminal": 7}, "branch": "dev", "cwd": null}),
        ),
    ] {
        assert_wire(
            &SpawnAgent,
            wire,
            LaunchReply::SpawnAgent {
                pane_id: TerminalId::new(7),
                branch: branch.map(str::to_owned),
                cwd: cwd.map(str::to_owned),
            },
        );
    }
}

#[test]
fn restart_agent_pane_pins_session_and_ordered_command() {
    for (session_id, command, wire) in [
        (
            None,
            ["/usr/bin/agent", "--first", "two words", "--last"],
            json!({"pane_id": {"Terminal": 9}, "session_id": null, "command": ["/usr/bin/agent", "--first", "two words", "--last"]}),
        ),
        (
            Some("session-3"),
            ["/other/agent", "resume", "session-3", "--last"],
            json!({"pane_id": {"Terminal": 9}, "session_id": "session-3", "command": ["/other/agent", "resume", "session-3", "--last"]}),
        ),
    ] {
        assert_wire(
            &RestartAgentPane,
            wire,
            LaunchReply::RestartAgentPane {
                pane_id: TerminalId::new(9),
                session_id: session_id.map(str::to_owned),
                command: command.map(str::to_owned).into(),
            },
        );
    }
    assert!(encode_launch_reply(
        &RestartAgentPane,
        LaunchReply::RestartAgentPane {
            pane_id: TerminalId::new(9),
            session_id: None,
            command: vec![],
        },
    )
    .is_err());
}

#[test]
fn agent_records_require_exact_keys_and_field_types() {
    let spawn = json!({"pane_id": {"Terminal": 7}, "branch": null, "cwd": null});
    let restart = json!({"pane_id": {"Terminal": 9}, "session_id": null, "command": ["agent"]});
    for (kind, valid, other_record, fields, extra, bad_fields) in [
        (
            SpawnAgent,
            &spawn,
            &restart,
            ["pane_id", "branch", "cwd"],
            "tab_id",
            [
                ("branch", json!(["dev"])),
                ("cwd", json!(false)),
                ("cwd", json!({"path": "/repo"})),
            ],
        ),
        (
            RestartAgentPane,
            &restart,
            &spawn,
            ["pane_id", "session_id", "command"],
            "branch",
            [
                ("session_id", json!(3)),
                ("command", json!("agent")),
                ("command", json!(["agent", 1])),
            ],
        ),
    ] {
        for field in fields {
            let mut missing = valid.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert_eq!(
                rejects_wire(&kind, missing).root_cause().to_string(),
                format!("missing {field} field"),
            );
        }
        let mut surplus = valid.clone();
        surplus[extra] = json!(5);
        assert_eq!(
            rejects_wire(&kind, surplus).root_cause().to_string(),
            format!("unexpected field {extra:?}"),
        );
        let mut misplaced = valid.clone();
        let value = misplaced
            .as_object_mut()
            .unwrap()
            .remove(fields[1])
            .unwrap();
        misplaced[extra] = value;
        assert_eq!(
            rejects_wire(&kind, misplaced).root_cause().to_string(),
            format!("missing {} field", fields[1]),
        );
        for (field, value) in bad_fields {
            let mut malformed = valid.clone();
            malformed[field] = value;
            rejects_wire(&kind, malformed);
        }
        for pane_id in [
            json!({"Plugin": 7}),
            json!(null),
            json!(7),
            json!({"Terminal": "7"}),
            json!({"Terminal": 7, "Plugin": 7}),
        ] {
            let mut malformed = valid.clone();
            malformed["pane_id"] = pane_id;
            rejects_wire(&kind, malformed);
        }
        for wire in [
            other_record.clone(),
            json!(null),
            json!({"Terminal": 7}),
            json!({"Plugin": 7}),
            json!([{"Terminal": 7}, null, null]),
            json!({"Ok": valid}),
            json!({"Err": "failed"}),
        ] {
            rejects_wire(&kind, wire);
        }
    }
    rejects_wire(
        &RestartAgentPane,
        json!({"pane_id": {"Terminal": 9}, "session_id": null, "command": []}),
    );
}

#[test]
fn writers_reject_every_other_reply_family() {
    let replies = [
        LaunchReply::NullableTerminal(None),
        LaunchReply::Terminal(TerminalId::new(0)),
        LaunchReply::NullablePlugin(None),
        LaunchReply::Plugin(PluginId::new(0)),
        LaunchReply::SpawnAgent {
            pane_id: TerminalId::new(0),
            branch: None,
            cwd: None,
        },
        LaunchReply::RestartAgentPane {
            pane_id: TerminalId::new(0),
            session_id: None,
            command: vec!["agent".into()],
        },
    ];
    let kinds = BARE_CASES.iter().map(|(kind, family)| {
        let index = match family {
            NullableTerminal => 0,
            Terminal => 1,
            NullablePlugin => 2,
            Plugin => 3,
        };
        (kind, index)
    });
    for (kind, accepted) in kinds.chain([(&SpawnAgent, 4), (&RestartAgentPane, 5)]) {
        for (index, reply) in replies.iter().enumerate() {
            let result = encode_launch_reply(kind, reply.clone());
            assert_eq!(result.is_ok(), index == accepted, "{kind}/{reply:?}");
            if let Err(error) = result {
                assert!(error.to_string().contains(&kind.to_string()));
            }
        }
    }
}

#[test]
fn scoped_projection_rejects_unrelated_selectors() {
    for kind in [FsRead, OpenCommandPaneInNewTab] {
        rejects_wire(&kind, json!({"Terminal": 17}));
        assert!(
            encode_launch_reply(&kind, LaunchReply::Terminal(TerminalId::new(17)))
                .unwrap_err()
                .to_string()
                .contains(&kind.to_string())
        );
    }
}

#[test]
fn legacy_launch_replies_remain_opaque_and_have_no_byte_positions() {
    for kind in BARE_CASES
        .iter()
        .map(|(kind, _)| kind)
        .chain([&SpawnAgent, &RestartAgentPane])
    {
        let opaque = json!({"unexpected": [{"$yinz_bytes": "AA=="}]});
        rejects_wire(kind, opaque.clone());
        assert_eq!(
            encode_reply(kind, SuccessReply::Json(opaque.clone())).unwrap(),
            opaque,
        );
        assert_eq!(
            decode_reply(kind, opaque.clone()).unwrap(),
            SuccessReply::Json(opaque),
        );
        assert!(!has_typed_reply(kind), "{kind}");
        assert!(
            !is_reply_byte_path(kind, &["unexpected".into(), "0".into()]),
            "{kind}"
        );
    }
}

pub(super) fn check_shared_sdk_launch_replies() {
    use yinz_plugin_protocol::{decode_typed_reply, encode_typed_reply, TypedReply};
    for (kind, family) in BARE_CASES {
        for number in [0, 17, u32::MAX] {
            let term = TerminalId::new(number);
            let plugin = PluginId::new(number);
            let (tag, opposite, variant) = match family {
                NullableTerminal => (
                    "Terminal",
                    "Plugin",
                    LaunchReply::NullableTerminal(Some(term)),
                ),
                Terminal => ("Terminal", "Plugin", LaunchReply::Terminal(term)),
                NullablePlugin => (
                    "Plugin",
                    "Terminal",
                    LaunchReply::NullablePlugin(Some(plugin)),
                ),
                Plugin => ("Plugin", "Terminal", LaunchReply::Plugin(plugin)),
            };
            let wire = json!({tag:number});
            assert_eq!(
                decode_typed_reply(kind, wire.clone()).unwrap(),
                TypedReply::Launch(variant.clone())
            );
            assert_eq!(
                encode_typed_reply(kind, TypedReply::Launch(variant.clone())).unwrap(),
                wire
            );
            assert!(
                decode_typed_reply(kind, json!({opposite:number})).is_err(),
                "{kind}"
            );
            assert!(
                decode_typed_reply(kind, json!({tag:[number]})).is_err(),
                "{kind}"
            );
            for wrong in [
                LaunchReply::NullableTerminal(Some(term)),
                LaunchReply::Terminal(term),
                LaunchReply::NullablePlugin(Some(plugin)),
                LaunchReply::Plugin(plugin),
            ] {
                if variant != wrong {
                    assert!(
                        encode_typed_reply(kind, TypedReply::Launch(wrong)).is_err(),
                        "{kind}"
                    );
                }
            }
        }
        match family {
            NullableTerminal | NullablePlugin => {
                let variant = if matches!(family, NullableTerminal) {
                    LaunchReply::NullableTerminal(None)
                } else {
                    LaunchReply::NullablePlugin(None)
                };
                assert_eq!(
                    decode_typed_reply(kind, Value::Null).unwrap(),
                    TypedReply::Launch(variant.clone())
                );
                assert_eq!(
                    encode_typed_reply(kind, TypedReply::Launch(variant)).unwrap(),
                    Value::Null
                );
            },
            Terminal | Plugin => assert!(decode_typed_reply(kind, Value::Null).is_err(), "{kind}"),
        }
    }
}
