use super::*;
#[test]
fn response_validation_and_reply_correlation() {
    let mut env = crate::test_env::test_env();
    let (slot, mut receiver) = yinz_bus::web::ReplySlot::new();
    env.web_pending.lock().unwrap().insert(1, slot.clone());
    respond(&mut env, 2, "invalid".into()).unwrap();
    assert!(!slot.is_closed());
    respond(&mut env, 1, r#"{"status":200,"headers":{"content-type":"application/json","x-yinz-test":"yes"},"body":"{}"}"#.into()).unwrap();
    assert!(matches!(
        receiver.try_recv().unwrap(),
        WebReply::Response(_)
    ));
    respond(&mut env, 1, "invalid duplicate".into()).unwrap();
    for value in [
        r#"{"status":199,"headers":{},"body":""}"#,
        r#"{"status":304,"headers":{"content-type":"text/plain"},"body":"x"}"#,
        r#"{"status":200,"headers":{},"body":"x"}"#,
        r#"{"status":200,"headers":{"set-cookie":"secret"},"body":""}"#,
        r#"{"status":200,"headers":{"content-type":"text/plain\r\nx: injected"},"body":"x"}"#,
    ] {
        assert!(validate_response(value).is_err(), "{value}");
    }
    for location in ["//host", "/\\host", "/%2fhost", "https://host", "/%0aevil"] {
        assert!(!safe_location(location));
    }
    assert!(safe_location("/login?next=ok"));
}
#[test]
fn matching_invalid_response_fails_once() {
    let mut env = crate::test_env::test_env();
    let (slot, mut receiver) = yinz_bus::web::ReplySlot::new();
    env.web_pending.lock().unwrap().insert(3, slot);
    respond(&mut env, 3, "invalid".into()).unwrap();
    assert!(matches!(receiver.try_recv().unwrap(), WebReply::Failed(_)));
}

#[test]
fn command_permissions_identity_and_instance_slots() {
    use yinz_types::data::{PermissionStatus, PermissionType, PluginCommand};
    let mut env = crate::test_env::test_env();
    let commands = [
        PluginCommand::HttpRespond {
            request_id: 1,
            response: "invalid".into(),
        },
        PluginCommand::HttpAssets {
            prefix: "/static/".into(),
            directory: "static".into(),
        },
        PluginCommand::HttpPublish {
            path: "/".into(),
            content_type: "text/html; charset=utf-8".into(),
            body: "".into(),
        },
        PluginCommand::AgentView {
            id: "x".into(),
            request: "{}".into(),
        },
    ];
    for command in &commands {
        assert_eq!(
            crate::yinz_exports::check_command_permission(&env, command),
            (PermissionStatus::Denied, Some(PermissionType::RunCommands))
        );
    }
    *env.permissions.lock().unwrap() = Some(std::collections::HashSet::from([
        PermissionType::RunCommands,
    ]));
    for command in &commands[1..] {
        let error = crate::yinz_exports::run_plugin_command(&mut env, command.clone()).unwrap_err();
        assert!(format!("{error:#}").contains(RESERVED), "{error:#}");
    }
    assert!(!is_web_plugin(&env));
    env.web.set_target(Some(env.plugin_id));
    assert!(is_web_plugin(&env));
    let mut peer = crate::test_env::test_env();
    let (slot, mut receiver) = yinz_bus::web::ReplySlot::new();
    env.web_pending.lock().unwrap().insert(1, slot.clone());
    respond(&mut peer, 1, "invalid".into()).unwrap();
    assert!(!slot.is_closed());
    env.close_web();
    assert!(matches!(
        receiver.try_recv().unwrap(),
        WebReply::Unavailable { .. }
    ));
}
#[test]
fn response_boundaries_and_redirect_attacks() {
    for status in [200, 599] {
        let value = serde_json::json!({"status":status,"headers":{"content-type":"text/plain"},"body":"x".repeat(MAX_RESPONSE_BODY)});
        assert!(validate_response(&value.to_string()).is_ok());
    }
    let value = serde_json::json!({"status":200,"headers":{"content-type":"text/plain"},"body":"x".repeat(MAX_RESPONSE_BODY+1)});
    assert!(validate_response(&value.to_string()).is_err());
    for value in [
        serde_json::json!({"status":200.5,"headers":{},"body":""}),
        serde_json::json!({"status":600,"headers":{},"body":""}),
        serde_json::json!({"status":200,"headers":{"x-yinz-":"empty suffix"},"body":""}),
    ] {
        assert!(validate_response(&value.to_string()).is_err());
    }
    for location in [
        "/%09/host",
        "/%1f/host",
        "/%7f/host",
        "/%5Chost",
        "/%2Fhost",
    ] {
        assert!(!safe_location(location));
    }
    for status in [200, 302] {
        let value =
            serde_json::json!({"status":status,"headers":{"location":"/login?x=y"},"body":""});
        assert_eq!(validate_response(&value.to_string()).is_ok(), status == 302);
    }
}

#[test]
fn web_agents_annotations_permission_is_captured_only_after_command_admission() {
    use yinz_runtime::channels::{self, SenderWithContext};
    use yinz_types::data::{PermissionType::*, PluginCommand, PluginTag};
    use yinz_types::input::layout::RunPluginLocation;
    let mut env = crate::test_env::test_env();
    let (tx, rx) = channels::unbounded();
    env.senders.to_plugin = Some(SenderWithContext::new(tx));
    let command = PluginCommand::AgentView {
        id: "selected".into(),
        request: r#"{"op":"list","pane_annotation_keys":["swamp.issue"]}"#.into(),
    };
    for (configured, builtin, grants, admitted) in [
        (true, false, vec![], None),
        (true, false, vec![ReadApplicationState], None),
        (false, false, vec![RunCommands, ReadApplicationState], None),
        (true, false, vec![RunCommands], Some(false)),
        (
            true,
            false,
            vec![RunCommands, ReadApplicationState],
            Some(true),
        ),
        (false, true, vec![], Some(true)),
    ] {
        env.web.set_target(configured.then_some(env.plugin_id));
        if builtin {
            env.plugin_config.location = RunPluginLocation::Yinz(PluginTag::new("web"));
        }
        *env.permissions.lock().unwrap() = Some(grants.into_iter().collect());
        let result = crate::yinz_exports::run_plugin_command(&mut env, command.clone());
        if let Some(read) = admitted {
            result.unwrap();
            let (crate::PluginInstruction::Web(yinz_bus::web::WebInstruction::AgentView(call)), _) =
                rx.try_recv().unwrap()
            else {
                panic!("expected AgentView")
            };
            assert_eq!(call.can_read_pane_metadata, read);
        } else {
            if configured {
                assert_eq!(
                    crate::yinz_exports::check_command_permission(&env, &command).1,
                    Some(RunCommands)
                );
            } else {
                assert!(format!("{:#}", result.unwrap_err()).contains(RESERVED));
            }
            assert!(rx.is_empty());
        }
    }
}
