use super::*;
use std::str::FromStr;
use yinz_bus::server_instruction::ServerInstruction;
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_types::data::{
    InputLayer, KeyWithModifier, LayerBinding, PermissionStatus, PermissionType,
};
use yinz_types::input::actions::Action;

const GRANTS: [PermissionType; 2] = [
    PermissionType::InterceptInput,
    PermissionType::RunActionsAsUser,
];
const GENERATION: u64 = 9;

fn command(bindings: &[&[&str]]) -> PluginCommand {
    PluginCommand::SetInputLayer {
        layer: Some(InputLayer {
            bindings: bindings
                .iter()
                .map(|keys| LayerBinding {
                    keys: keys
                        .iter()
                        .map(|key| KeyWithModifier::from_str(key).unwrap())
                        .collect(),
                    actions: vec![Action::NoOp],
                })
                .collect(),
            swallow_unmatched: true,
        }),
    }
}

fn env() -> PluginEnv {
    let mut env = crate::test_env::test_env();
    *env.permissions.lock().unwrap() = Some(GRANTS.into());
    env.generation = Some(GENERATION);
    env
}

/// Run the command through the dispatcher against a server that gives `answer`, and return the
/// owner the server was given with the reply.
fn dispatch(
    mut env: PluginEnv,
    command: PluginCommand,
    answer: Option<Result<(), String>>,
) -> (u64, Result<serde_json::Value, String>) {
    let (to_server, server) = channels::unbounded();
    env.senders.to_server = Some(SenderWithContext::new(to_server));
    let (to_plugin, plugin) = channels::unbounded();
    env.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
    let client = env.client_id;
    let PluginCommand::SetInputLayer { layer: expected } = command.clone() else {
        unreachable!()
    };
    // The plugin thread hears of every change, and that a refused layer is not there.
    let mut reports = vec![expected.is_some()];
    if matches!(answer, Some(Err(_))) {
        reports.push(false);
    }
    let host = std::thread::spawn(move || {
        let (instruction, _) = server
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        let ServerInstruction::SetInputLayer {
            generation,
            client_id,
            layer,
            reply: Some(reply),
        } = instruction
        else {
            panic!("expected a key layer, got {instruction:?}");
        };
        assert_eq!(client_id, Some(client));
        assert_eq!(layer, expected);
        if let Some(answer) = answer {
            reply.send(answer).unwrap();
        }
        generation
    });
    let wire = yinz_plugin_protocol::encode_command(command).unwrap();
    let reply = run_plugin_command(
        &mut env,
        yinz_plugin_protocol::decode_command(wire).unwrap(),
    );
    let reported: Vec<_> = plugin
        .try_iter()
        .map(|(instruction, _)| match instruction {
            PluginInstruction::InputLayerHeld {
                client_id, held, ..
            } if client_id == client => held,
            other => panic!("unexpected instruction {other:?}"),
        })
        .collect();
    assert_eq!(reported, reports);
    (
        host.join().unwrap(),
        reply
            .map(DecodedResponse::expect_json)
            .map_err(|error| format!("{error:#}")),
    )
}

#[test]
fn input_layer_reaches_the_server_and_answers_null() {
    for command in [
        command(&[&["j"], &["Ctrl d"]]),
        command(&[&["g", "g"], &["Ctrl x", "b"], &["Ctrl x", "c", "b"], &["b"]]),
        command(&[]),
        PluginCommand::SetInputLayer { layer: None },
    ] {
        assert_eq!(
            dispatch(env(), command, Some(Ok(()))),
            (GENERATION, Ok(serde_json::Value::Null))
        );
    }
}

#[test]
fn input_layer_of_a_worker_belongs_to_its_parent() {
    let mut env = env();
    env.workers = Some(std::sync::Arc::new(crate::background_worker::Workers::new(
        4,
    )));
    let (owner, reply) = dispatch(env, command(&[&["j"]]), Some(Ok(())));
    assert_eq!((owner, reply), (4, Ok(serde_json::Value::Null)));
}

#[test]
fn input_layer_refusals_and_missing_answers_are_errors() {
    let refusal = Some(Err("client 7 is not attached".into()));
    let (_, reply) = dispatch(env(), command(&[&["j"]]), refusal);
    assert!(reply.unwrap_err().contains("client 7 is not attached"));

    let (_, reply) = dispatch(env(), command(&[&["j"]]), None);
    assert!(reply.unwrap_err().contains("did not confirm"));

    let mut closed = env();
    let (to_server, server) = channels::unbounded();
    closed.senders.to_server = Some(SenderWithContext::new(to_server));
    drop(server);
    assert!(run_plugin_command(&mut closed, command(&[&["j"]])).is_err());
}

#[test]
fn input_layer_with_invalid_bindings_is_refused_before_the_server_hears_of_it() {
    let mut env = env();
    let (to_server, server) = channels::unbounded();
    env.senders.to_server = Some(SenderWithContext::new(to_server));
    let cases: [(&[&[&str]], &str); 9] = [
        (&[&["j"], &[]], "binding 1 has 0 keys"),
        (&[&["j"], &["k"], &["j"]], "binding 2 repeats"),
        (&[&["g", "g"], &["g", "g"]], "binding 1 repeats"),
        // Two spellings of one key.
        (&[&["A"], &["Shift a"]], "binding 1 repeats"),
        // One binding's keys start another's.
        (
            &[&["g"], &["g", "g"]],
            "binding 0 (g) start those of binding 1 (g, g)",
        ),
        (
            &[&["g", "g"], &["g"]],
            "binding 1 (g) start those of binding 0 (g, g)",
        ),
        (
            &[&["a", "b", "c"], &["b"], &["a", "b"]],
            "binding 2 (a, b) start those of binding 0 (a, b, c)",
        ),
        (
            &[&["a", "b", "c"], &["a"]],
            "binding 1 (a) start those of binding 0 (a, b, c)",
        ),
        (
            &[&["A"], &["Shift a", "b"]],
            "binding 0 (Shift a) start those of binding 1 (Shift a, b)",
        ),
    ];
    for (bindings, reason) in cases {
        let error = run_plugin_command(&mut env, command(bindings))
            .map(drop)
            .unwrap_err();
        assert!(format!("{error:#}").contains(reason), "{error:#}");
    }
    assert!(server.try_recv().is_err());
}

#[test]
fn input_layer_needs_both_permissions() {
    let mut env = env();
    let (to_server, server) = channels::unbounded();
    env.senders.to_server = Some(SenderWithContext::new(to_server));
    for (granted, missing) in [
        (vec![], PermissionType::InterceptInput),
        (
            vec![PermissionType::RunActionsAsUser],
            PermissionType::InterceptInput,
        ),
        (
            vec![PermissionType::InterceptInput],
            PermissionType::RunActionsAsUser,
        ),
    ] {
        *env.permissions.lock().unwrap() = Some(granted.into_iter().collect());
        for command in [
            command(&[&["j"]]),
            PluginCommand::SetInputLayer { layer: None },
        ] {
            assert_eq!(
                permissions::check_command_permission(&env, &command),
                (PermissionStatus::Denied, Some(missing))
            );
            assert!(run_plugin_command(&mut env, command).is_err());
        }
    }
    assert!(server.try_recv().is_err());
    *env.permissions.lock().unwrap() = Some(GRANTS.into());
    assert_eq!(
        permissions::check_command_permission(&env, &command(&[&["j"]])),
        (PermissionStatus::Granted, None)
    );
}
