use crate::{agent_policy::AgentPolicy, shared_test::SharedTest};
use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    v1::{Finished, Operation, Port, Value},
    *,
};

/// Every field of the captured value appears in the actual one; the capture omits typed fields.
fn contains(actual: &Json, captured: &Json) -> bool {
    match captured.as_object() {
        Some(fields) => fields.iter().all(|(key, value)| {
            actual
                .get(key)
                .is_some_and(|actual| contains(actual, value))
        }),
        None => actual == captured,
    }
}

fn compare_turn<P: Plugin>(
    test: &mut Harness<P>,
    fixture: &Json,
    step: &Json,
    deliver: impl FnOnce(&mut Harness<P>) -> Finished,
) -> Finished {
    let start = test.commands().len();
    let commands = step["commands"].as_array().unwrap();
    for expected in commands {
        let command = protocol::decode_command(expected[0].clone()).unwrap();
        let reply = match command {
            PluginCommand::GetPluginIds => protocol::decode_typed_reply(
                &CommandType::GetPluginIds,
                fixture["plugin_ids"].clone(),
            )
            .unwrap(),
            PluginCommand::Subscribe(_)
            | PluginCommand::RequestPluginPermissions(_)
            | PluginCommand::RenamePluginPane(..)
            | PluginCommand::SwitchToMode(_)
            | PluginCommand::Notify(..) => TypedReply::Unit(()),
            other => panic!("missing reply for fixture command: {other:?}"),
        };
        test.expect(command, reply).unwrap();
    }
    let finished = deliver(test);
    test.verify().unwrap();
    let actual = &test.commands()[start..];
    assert_eq!(actual.len(), commands.len(), "step {}", step["step"]);
    for (record, expected) in actual.iter().zip(commands) {
        assert_eq!(
            record.call.actor,
            Some(Some(Actor {
                id: expected[1].as_u64().unwrap().try_into().unwrap(),
                generation: None,
            })),
        );
        if matches!(
            record.decoded,
            Some(PluginCommand::RequestPluginPermissions(_))
        ) {
            assert_eq!(
                record.call.permission_id.as_deref(),
                Some("shared-test.rename")
            );
        } else {
            assert_eq!(record.call.permission_id, None);
        }
    }
    assert_eq!(finished.output, Port::Text(String::new()));
    finished
}

#[test]
fn shared_test_pane() {
    let fixture: Json = include_str!("fixtures/shared-test.json").parse().unwrap();
    let mut test = Harness::start(SharedTest::default(), parent()).unwrap();
    let actor = Actor {
        id: 1,
        generation: None,
    };
    for step in fixture["steps"].as_array().unwrap() {
        let input = &step["input"];
        let result = &step["result"];
        let finished = compare_turn(&mut test, &fixture, step, |test| {
            match input[0].as_str().unwrap() {
                "load" => {
                    let loaded = test.load(actor.clone(), BTreeMap::new(), false).unwrap();
                    assert_eq!(test.commands().len(), 3);
                    let id = test.commands()[1].call.permission_id.clone().unwrap();
                    let completion = test
                        .call(
                            Some(actor.clone()),
                            Operation::PermissionResult(Permission {
                                id,
                                outcome: Ok(PermissionStatus::Granted),
                            }),
                        )
                        .unwrap();
                    assert_eq!(completion.value, Ok(Value::Unit));
                    assert!(!completion.render_requested);
                    assert_eq!(completion.diagnostics, Port::Text(String::new()));
                    Ok(loaded)
                },
                "update" => test.update(
                    actor.clone(),
                    protocol::decode_event(input[1].clone()).unwrap(),
                ),
                "render" => test.render(
                    actor.clone(),
                    input[1].as_u64().unwrap().try_into().unwrap(),
                    input[2].as_u64().unwrap().try_into().unwrap(),
                ),
                other => panic!("unexpected fixture input: {other}"),
            }
            .unwrap()
        });
        let value = result
            .as_str()
            .map_or(Value::Unit, |frame| Value::Frame(frame.into()));
        assert_eq!(finished.value, Ok(value));
        assert_eq!(finished.render_requested, result.as_bool().unwrap_or(false));
        assert!(finished.loaded);
        assert_eq!(finished.diagnostics, Port::Text(String::new()));
    }
}

#[test]
fn agent_policy_headless() {
    let fixture: Json = include_str!("fixtures/agent-policy.json").parse().unwrap();
    let mut test = Harness::start(AgentPolicy, parent()).unwrap();
    assert!(!test
        .ready()
        .capabilities
        .iter()
        .any(|name| name == "render"));
    let actor = Actor {
        id: 1,
        generation: None,
    };

    let (render, deliveries) = fixture["steps"].as_array().unwrap().split_last().unwrap();
    assert_eq!(render["input"]["render"], json!([1, 80]));
    assert_eq!(render["result"], "");
    assert_eq!(render["commands"], json!([]));
    assert_eq!(render["diagnostics"], json!([]));
    assert!(!AgentPolicy::pane(&BTreeMap::new()));

    for step in deliveries {
        let input = &step["input"];
        let finished = compare_turn(&mut test, &fixture, step, |test| {
            if input.get("load").is_some() {
                test.load(actor.clone(), BTreeMap::new(), false)
            } else {
                let mut event = input.get("update").unwrap().clone();
                if event["Hook"]["point"] == "agent_waiting" {
                    event["Hook"]["payload"]["agent"]["state"] = json!("Waiting");
                }
                test.update(actor.clone(), protocol::decode_event(event).unwrap())
            }
            .unwrap()
        });
        assert!(finished.loaded);
        assert_eq!(finished.value, Ok(Value::Unit));
        assert_eq!(
            finished.render_requested,
            step["result"].as_bool().unwrap_or(false)
        );
        let Port::Text(log) = finished.diagnostics else {
            panic!("expected diagnostic text")
        };
        let diagnostics: Vec<_> = log
            .lines()
            .map(|line| {
                let (point, payload) = line.strip_prefix("hook ").unwrap().split_once(' ').unwrap();
                json!([point, payload.parse::<Json>().unwrap()])
            })
            .collect();
        let captured = step["diagnostics"].as_array().unwrap();
        assert_eq!(diagnostics.len(), captured.len());
        for (actual, captured) in diagnostics.iter().zip(captured) {
            assert_eq!(actual[0], captured[0]);
            assert!(
                contains(&actual[1], &captured[1]),
                "{actual} lost a field of {captured}"
            );
        }
    }
}
