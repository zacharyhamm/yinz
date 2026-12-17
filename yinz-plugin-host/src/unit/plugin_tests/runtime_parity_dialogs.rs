use super::runtime_parity::json_reply;
use super::runtime_parity::{default_reply, Responder, WasmReference};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc,
    },
};
use yinz_types::{
    data::{Event, PluginCommand},
    keys::{BareKey, KeyWithModifier},
};

#[test]
fn shared_test_actual_wasm_steel_acting_clients_render_sweeps_and_actions() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "shared_test_actual_wasm_steel_acting_clients_render_sweeps_and_actions",
    );
    let root = tempfile::tempdir().unwrap();
    use yinz_builtins::shared_test::SharedTest;
    use yinz_plugin_sdk::{
        testing::{parent, Harness},
        v1, Actor, Permission, PermissionStatus,
    };

    let ids = |id: u32| serde_json::json!({"plugin_id":42,"client_id":id,"yinz_pid":0,"initial_cwd":"","hostname":"","host_id":"","max_session_name_bytes":null});
    let client = Arc::new(AtomicU32::new(1));
    let acting = client.clone();
    let responder: Responder = Arc::new(move |command| match command {
        PluginCommand::GetPluginIds => Some(json_reply(ids(acting.load(Ordering::SeqCst)))),
        PluginCommand::OpenTerminalFloating(..) => Some(json_reply(())),
        _ => default_reply(command),
    });
    let mut wasm = WasmReference::new("shared-test", BTreeMap::new(), root.path(), responder);
    let mut sdk = Harness::start(SharedTest::default(), parent()).unwrap();
    let expect = |sdk: &mut Harness<SharedTest>, commands: Vec<Value>, id| {
        for command in commands {
            let reply = if command == "GetPluginIds" {
                ids(id)
            } else {
                Value::Null
            };
            sdk.expect_raw(command, Ok(reply));
        }
    };
    let actor = |id| Actor {
        id,
        generation: None,
    };
    expect(&mut sdk, wasm.take_commands(), 1);
    sdk.load(actor(1), BTreeMap::new(), false).unwrap();
    let id = sdk.commands()[1].call.permission_id.clone().unwrap();
    sdk.call(
        Some(actor(1)),
        v1::Operation::PermissionResult(Permission {
            id,
            outcome: Ok(PermissionStatus::Granted),
        }),
    )
    .unwrap();
    sdk.verify().unwrap();

    for id in [1, 10, 1, 10, 2, 10, 2, 1] {
        client.store(id, Ordering::SeqCst);
        for bare in [
            None,
            Some(BareKey::Char('x')),
            Some(BareKey::Char('m')),
            Some(BareKey::Char('f')),
            Some(BareKey::Esc),
        ] {
            if let Some(bare) = bare {
                let event = Event::Key(KeyWithModifier::new(bare));
                let redraw = wasm.update(&event);
                expect(&mut sdk, wasm.take_commands(), id);
                assert_eq!(
                    sdk.update(actor(id), event).unwrap().render_requested,
                    redraw
                );
                sdk.verify().unwrap();
            }
            let frame = wasm.render(10, 120);
            expect(&mut sdk, wasm.take_commands(), id);
            assert_eq!(
                sdk.render(actor(id), 10, 120).unwrap().value,
                Ok(v1::Value::Frame(frame))
            );
            sdk.verify().unwrap();
        }
    }
}
