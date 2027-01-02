use super::*;
use std::str::FromStr;
use yinz_bus::server_instruction::ServerInstruction;
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_types::data::{
    ExpectedBindings, InputMode, KeyWithModifier, PermissionType, RebindOutcome,
};
use yinz_types::input::actions::Action;

fn command(write_config_to_disk: bool) -> PluginCommand {
    let key = |text| KeyWithModifier::from_str(text).unwrap();
    let toggle = vec![Action::SwitchToMode {
        input_mode: InputMode::Normal,
    }];
    PluginCommand::RebindKeysGuarded {
        keys_to_rebind: vec![(InputMode::Locked, key("Alt g"), toggle.clone())],
        keys_to_unbind: vec![(InputMode::Locked, key("Ctrl g"))],
        write_config_to_disk,
        expected: Box::new(ExpectedBindings {
            session_name: Some("work".into()),
            mode: InputMode::Locked,
            base_mode: Some(InputMode::Locked),
            kitty_keyboard: None,
            keybinds: vec![(InputMode::Locked, vec![(key("Ctrl g"), toggle)])],
        }),
    }
}

/// Run the command through the dispatcher against a server that gives `answer`.
fn dispatch(
    command: PluginCommand,
    answer: Option<RebindOutcome>,
) -> Result<serde_json::Value, String> {
    let mut env = crate::test_env::test_env();
    env.runner = Some(yinz_plugin_protocol::v1::Ready {
        exchange_id: 1,
        version: 1,
        runner: yinz_plugin_protocol::v1::Identity {
            name: yinz_plugin_protocol::SDK_RUNNER.into(),
            version: "0.1.2".into(),
        },
        capabilities: vec![],
    });
    *env.permissions.lock().unwrap() = Some([PermissionType::Reconfigure].into());
    let (to_server, server) = channels::unbounded();
    env.senders.to_server = Some(SenderWithContext::new(to_server));
    let client = env.client_id;
    let expected = command.clone();
    let host = std::thread::spawn(move || {
        let (instruction, _) = server
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        let ServerInstruction::RebindKeysGuarded {
            client_id,
            rebind,
            reply,
        } = instruction
        else {
            panic!("expected a guarded rebinding, got {instruction:?}");
        };
        assert_eq!(client_id, client);
        assert_eq!(
            rebind.withheld_actions,
            [
                yinz_types::input::actions::ActionKind::OpenSessions,
                yinz_types::input::actions::ActionKind::RunMacro
            ]
        );
        let sent = PluginCommand::RebindKeysGuarded {
            keys_to_rebind: rebind.keys_to_rebind,
            keys_to_unbind: rebind.keys_to_unbind,
            write_config_to_disk: rebind.write_config_to_disk,
            expected: Box::new(rebind.expected),
        };
        assert_eq!(format!("{sent:?}"), format!("{expected:?}"));
        if let Some(outcome) = answer {
            reply.send(outcome).unwrap();
        }
    });
    let wire = yinz_plugin_protocol::encode_command(command).unwrap();
    let reply = run_plugin_command(
        &mut env,
        yinz_plugin_protocol::decode_command(wire).unwrap(),
    );
    host.join().unwrap();
    reply
        .map(DecodedResponse::expect_json)
        .map_err(|error| format!("{error:#}"))
}

#[test]
fn guarded_rebind_returns_each_outcome() {
    for (outcome, wire) in [
        (
            RebindOutcome::Conflict {
                reason: "the input mode changed".into(),
            },
            serde_json::json!({"Conflict": {"reason": "the input mode changed"}}),
        ),
        (RebindOutcome::Applied, serde_json::json!("Applied")),
        (RebindOutcome::Saved, serde_json::json!("Saved")),
        (
            RebindOutcome::AppliedNotSaved {
                file_path: Some("/config/yinz-managed.kdl".into()),
                reason: "read-only".into(),
            },
            serde_json::json!({"AppliedNotSaved": {
                "file_path": "/config/yinz-managed.kdl", "reason": "read-only"
            }}),
        ),
    ] {
        assert_eq!(dispatch(command(true), Some(outcome)), Ok(wire));
    }
}

#[test]
fn guarded_rebind_without_an_answer_is_an_error_not_an_outcome() {
    let error = dispatch(command(false), None).unwrap_err();
    assert!(error.contains("did not confirm"), "{error}");
}

#[test]
fn guarded_rebind_needs_the_reconfigure_permission() {
    use yinz_types::data::PermissionStatus;

    let env = crate::test_env::test_env();
    let check = || permissions::check_command_permission(&env, &command(false));
    let denied = (PermissionStatus::Denied, Some(PermissionType::Reconfigure));
    assert_eq!(check(), denied);
    *env.permissions.lock().unwrap() = Some([PermissionType::ChangeApplicationState].into());
    assert_eq!(check(), denied);
    *env.permissions.lock().unwrap() = Some([PermissionType::Reconfigure].into());
    assert_eq!(check(), (PermissionStatus::Granted, None));
}
