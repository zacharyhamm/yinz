use crate::shared_test::SharedTest;
use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    v1::{Operation, Value},
    *,
};

fn actor(id: u32) -> Actor {
    Actor {
        id,
        generation: None,
    }
}

fn ids(test: &mut Harness<SharedTest>, id: u32) {
    let fixture: Json = include_str!("fixtures/shared-test.json").parse().unwrap();
    let mut reply = fixture["plugin_ids"].clone();
    reply["client_id"] = json!(id);
    test.expect_raw(json!("GetPluginIds"), Ok(reply));
}

fn start() -> Harness<SharedTest> {
    let mut test = Harness::start(SharedTest::default(), parent()).unwrap();
    test.expect_raw(json!({"Subscribe":["Key"]}), Ok(Json::Null));
    test.expect_raw(
        json!({"RequestPluginPermissions":["ChangeApplicationState"]}),
        Ok(Json::Null),
    );
    ids(&mut test, 1);
    test.load(actor(1), BTreeMap::new(), false).unwrap();
    test.verify().unwrap();
    test
}

#[test]
fn shared_test_instances_counts_actions_and_retired_clients() {
    use yinz_plugin_sdk::types::data::{BareKey, KeyWithModifier};
    let frame = |test: &mut Harness<SharedTest>, id| {
        ids(test, id);
        let Ok(Value::Frame(frame)) = test.render(actor(id), 1, 1).unwrap().value else {
            panic!()
        };
        test.verify().unwrap();
        frame
    };
    let mut test = start();
    assert!(
        !test
            .update(actor(1), Event::InputReceived)
            .unwrap()
            .render_requested
    );
    assert!(frame(&mut test, 1).contains("owner: 1\trendered for: [ClientId(1)]"));
    assert!(frame(&mut test, 10).contains("you are client 10\towner: 1"));
    for (id, bare, action) in [
        (10, BareKey::Char('x'), None),
        (
            2,
            BareKey::Char('m'),
            Some(json!({"SwitchToMode":"Locked"})),
        ),
        (
            10,
            BareKey::Char('f'),
            Some(json!({"OpenTerminalFloating":[{"path":".","line_number":null,"cwd":null},null]})),
        ),
        (1, BareKey::Esc, Some(json!("CloseSelf"))),
    ] {
        ids(&mut test, id);
        if let Some(command) = action {
            test.expect_raw(command, Ok(Json::Null));
        }
        let key = KeyWithModifier::new(bare).with_ctrl_modifier();
        assert!(
            test.update(actor(id), Event::Key(key))
                .unwrap()
                .render_requested
        );
        test.verify().unwrap();
        assert_eq!(
            test.commands().last().unwrap().call.actor,
            Some(Some(actor(id)))
        );
    }
    let next = frame(&mut test, 10);
    assert!(next.contains("owner: 10\trendered for: [ClientId(1), ClientId(10)]"));
    assert!(next.contains("your presses: 2\ttotal: 4\tlast presser: 1"));
    assert!(next.contains("per client: 1 -> 1   2 -> 1   10 -> 2"));
    assert!(frame(&mut test, 10).contains("rendered for: [ClientId(10)]"));
    assert!(frame(&mut start(), 10).contains("your presses: 0\ttotal: 0\tlast presser: -"));
}

#[test]
fn shared_test_rename_requires_matching_grant() {
    let mut test = start();
    let id = test.commands()[1].call.permission_id.clone().unwrap();
    for (id, status) in [
        ("unrelated".to_owned(), PermissionStatus::Granted),
        (id, PermissionStatus::Denied),
    ] {
        test.call(
            Some(actor(1)),
            Operation::PermissionResult(Permission {
                id,
                outcome: Ok(status),
            }),
        )
        .unwrap();
    }
    test.verify().unwrap();
    assert_eq!(test.commands().len(), 3);
}
