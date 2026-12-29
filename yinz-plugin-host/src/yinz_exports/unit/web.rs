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
        PluginCommand::GetHttpSections,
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
    env.retire_services();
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

#[test]
fn web_section_command_needs_a_grant_and_a_shared_plugin_and_reports_why() {
    use yinz_types::data::{PermissionStatus, PermissionType, PluginCommand, PluginTag};
    use yinz_types::input::layout::{RunPlugin, RunPluginLocation, RunPluginOrAlias};
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir(data.path().join("web")).unwrap();
    std::fs::write(
        data.path().join("web/main.js"),
        "export function mount() {}",
    )
    .unwrap();
    let mut env = crate::test_env::test_env();
    env.generation = Some(7);
    env.resolved_source_path = Some(data.path().join("plugin.kdl"));
    let command = |id: &str, module: &str, directory: &str| PluginCommand::HttpSection {
        id: id.into(),
        label: "Lab".into(),
        module: module.into(),
        directory: directory.into(),
    };
    assert_eq!(
        crate::yinz_exports::check_command_permission(&env, &command("lab", "main.js", "web")),
        (PermissionStatus::Denied, Some(PermissionType::RunCommands))
    );
    *env.permissions.lock().unwrap() = Some([PermissionType::RunCommands].into());
    fn refused(env: &mut PluginEnv, command: PluginCommand) -> String {
        format!(
            "{:#}",
            crate::yinz_exports::run_plugin_command(env, command).unwrap_err()
        )
    }
    let error = refused(&mut env, command("lab", "main.js", "web"));
    assert!(error.contains("shared true"), "{error}");
    env.plugin_config
        .initial_userspace_configuration
        .insert("shared", "true");

    // Without the builtin app, a mistake is still refused and a valid section has no effect.
    let error = refused(&mut env, command("Lab", "main.js", "web"));
    assert!(error.contains("invalid section ID"), "{error}");
    crate::yinz_exports::run_plugin_command(&mut env, command("lab", "main.js", "missing"))
        .unwrap();
    let route = ["api", "plugins", "lab"].map(str::to_owned);
    assert_eq!(env.web.owner(&route), None);

    let site = yinz_types::web::SiteHandle::default();
    env.web = crate::web_host::WebHost::new(Some(site.clone()));
    env.web.configure(&yinz_bus::web::WebPluginParams {
        plugin: RunPluginOrAlias::RunPlugin(RunPlugin {
            location: RunPluginLocation::Yinz(PluginTag::new("web")),
            ..Default::default()
        }),
        site,
        application: Default::default(),
    });
    let error = refused(&mut env, command("lab", "main.js", "web"));
    assert!(error.contains("only a running plugin"), "{error}");
    env.web.register(
        env.plugin_id,
        7,
        env.web_pending.clone(),
        env.unavailable.clone(),
    );
    for (module, directory) in [
        ("main.js", "missing"),
        ("main.js", "../web"),
        ("other.js", "web"),
    ] {
        refused(&mut env, command("lab", module, directory));
        assert_eq!(env.web.owner(&route), None, "{module} {directory}");
    }
    crate::yinz_exports::run_plugin_command(&mut env, command("lab", "main.js", "web")).unwrap();
    assert_eq!(env.web.owner(&route), Some((env.plugin_id, 7)));
    let card = PluginCommand::HttpAgentCard(
        serde_json::from_value(serde_json::json!({
            "section":"lab","id":"issue","key":"swamp.issue","badge":true,
            "label":[{"prefix":"#","field":"id"}],"link":null
        }))
        .unwrap(),
    );
    assert!(refused(&mut env, card.clone()).contains("ReadApplicationState"));
    *env.permissions.lock().unwrap() = Some(
        [
            PermissionType::RunCommands,
            PermissionType::ReadApplicationState,
        ]
        .into(),
    );
    crate::yinz_exports::run_plugin_command(&mut env, card).unwrap();
    let error = refused(&mut env, PluginCommand::GetHttpSections);
    assert!(error.contains(RESERVED), "{error}");
}
