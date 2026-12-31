use super::*;

fn fixture(kind: &str) -> AgentProvider {
    AgentProvider {
        kind: kind.into(),
        executable: format!("/opt/bin/{kind}"),
        launch: AgentLaunch {
            prompt_args: vec!["--prompt".into(), "{value}".into()],
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn plugin_ownership_reload_detection_and_unload_preserve_snapshots() {
    let owner = 802_401;
    let mut descriptor = fixture("provider-test-owned");
    descriptor.aliases = vec!["provider-test-alias".into()];
    register(owner, descriptor.clone()).unwrap();
    let old = provider("provider-test-alias").unwrap();
    assert!(Arc::ptr_eq(
        &old,
        &registered_provider(&descriptor.kind).unwrap()
    ));
    with_snapshot(&[], || {
        with_current_snapshot(|| {
            assert!(registered_provider(&descriptor.kind).is_none());
            assert!(provider(&descriptor.kind).is_none());
        })
    });
    let mut model = descriptor.clone();
    model.executable = "/opt/provider-test-bin".into();
    with_snapshot(&[model], || {
        with_current_snapshot(|| {
            assert_eq!(
                registered_provider(&descriptor.kind).unwrap().executable,
                "/opt/provider-test-bin"
            );
            for name in [
                "provider-test-alias",
                "provider-test-bin",
                "PROVIDER-TEST-OWNED",
                "/opt/provider-test-owned",
                "provider-test-owned.js",
            ] {
                assert!(registered_provider(name).is_none());
                assert_eq!(
                    super::super::kind_of(name).as_deref(),
                    Some(descriptor.kind.as_str())
                );
            }
        })
    });
    assert_eq!(
        super::super::kind_of("/opt/bin/provider-test-alias.js").as_deref(),
        Some("provider-test-owned")
    );
    assert_eq!(
        super::super::kind_from_program_and_args(
            Path::new("node"),
            &["/opt/bin/provider-test-alias.js".into()]
        )
        .as_deref(),
        Some("provider-test-owned")
    );
    assert!(register(owner + 1, descriptor.clone()).is_err());
    let mut collision = fixture("provider-test-conflict");
    collision.aliases = descriptor.aliases.clone();
    assert!(register(owner + 1, collision).is_err());
    descriptor.executable = "/new/provider-test-owned".into();
    register(owner, descriptor).unwrap();
    assert_eq!(old.executable, "/opt/bin/provider-test-owned");
    assert_eq!(
        provider("provider-test-owned").unwrap().executable,
        "/new/provider-test-owned"
    );
    assert!(!unregister_owner(owner + 1));
    assert!(unregister_owner(owner));
    assert!(provider("provider-test-owned").is_none());
    assert!(super::super::kind_of("provider-test-alias").is_none());
}

#[test]
fn descriptors_reject_shadowing_unknown_fields_unsafe_artifacts_and_unbounded_input() {
    for name in ["", "Bad", "a/b", "x".repeat(33).as_str(), "codex"] {
        assert!(fixture(name).validate().is_err(), "{name}");
    }
    let mut descriptor = fixture("provider-test-validation");
    descriptor.executable = "/usr/bin/CODEX".into();
    assert!(descriptor.validate().is_err());
    for executable in ["/bin/sh", "/usr/bin/node", "env"] {
        descriptor.executable = executable.into();
        assert!(descriptor.validate().is_err());
    }
    descriptor.executable = "custom".into();
    descriptor.input = Some(AgentInput {
        submit_delay_ms: 10_001,
        ..Default::default()
    });
    assert!(descriptor.validate().is_err());
    descriptor.input = Some(AgentInput {
        newline: "\x1b".into(),
        ..Default::default()
    });
    assert!(descriptor.validate().is_err());
    descriptor.input = None;
    descriptor.hooks.push(AgentHookArtifact {
        path: "../escape.js".into(),
        marker: "owned".into(),
        content: "// owned".into(),
        ..Default::default()
    });
    assert!(descriptor.validate().is_err());
    descriptor.hooks[0].path = "agent/plugin.js".into();
    descriptor.validate().unwrap();
    descriptor.hooks[0].content.clear();
    assert!(descriptor.validate().is_err());
    assert!(serde_json::from_str::<AgentProvider>(
        r#"{"kind":"test","executable":"test","unknown":true}"#
    )
    .is_err());
}

#[test]
fn provider_skills_directory_follows_hook_path_rules_and_is_omitted_when_absent() {
    let mut descriptor = fixture("provider-skills-paths");
    assert!(serde_json::to_value(&descriptor)
        .unwrap()
        .get("skills")
        .is_none());
    for path in [
        "",
        ".",
        "..",
        "/abs/skills",
        "../skills",
        "demo/../../skills",
        "demo\\skills",
        "demo\nskills",
        "x".repeat(4097).as_str(),
    ] {
        descriptor.skills = Some(AgentSkillsDirectory {
            path: path.into(),
            ..Default::default()
        });
        let error = descriptor.validate().unwrap_err();
        assert!(error.contains("skills directory"), "{path:?}: {error}");
    }
    for (json, base) in [
        (r#"{"path":"demo/skills"}"#, AgentHookBase::Config),
        (
            r#"{"base":"home","path":"demo/skills"}"#,
            AgentHookBase::Home,
        ),
    ] {
        let skills: AgentSkillsDirectory = serde_json::from_str(json).unwrap();
        assert_eq!((skills.base, skills.path.as_str()), (base, "demo/skills"));
        descriptor.skills = Some(skills);
        descriptor.validate().unwrap();
        let encoded = serde_json::to_string(&descriptor).unwrap();
        assert_eq!(
            serde_json::from_str::<AgentProvider>(&encoded).unwrap(),
            descriptor
        );
    }
    assert!(serde_json::from_str::<AgentSkillsDirectory>(r#"{"path":"a","mode":1}"#).is_err());
}

#[test]
fn provider_registration_validates_then_drops_the_skills_directory() {
    let owner = 802_403;
    let mut descriptor = fixture("provider-skills-registered");
    descriptor.skills = Some(AgentSkillsDirectory {
        path: "../skills".into(),
        ..Default::default()
    });
    assert!(register(owner, descriptor.clone()).is_err());
    descriptor.skills.as_mut().unwrap().path = "demo/skills".into();
    register(owner, descriptor.clone()).unwrap();
    descriptor.skills = None;
    assert_eq!(provider(&descriptor.kind).unwrap().as_ref(), &descriptor);
    assert!(providers().contains(&descriptor));
    unregister_owner(owner);
}

#[test]
fn snapshot_validation_is_atomic_and_templates_preserve_argument_boundaries() {
    let owner = 802_402;
    let descriptor = fixture("provider-test-snapshot");
    register(owner, descriptor.clone()).unwrap();
    let mut invalid = descriptor.clone();
    invalid.input = Some(AgentInput {
        submit_key: "not a key".into(),
        ..Default::default()
    });
    assert!(replace_snapshot(vec![descriptor.clone(), invalid]).is_err());
    assert_eq!(provider(&descriptor.kind).unwrap().as_ref(), &descriptor);
    assert!(replace_snapshot(vec![descriptor.clone(), descriptor.clone()]).is_err());
    assert_eq!(
        expand_args(&descriptor.launch.prompt_args, "hello; $(echo nope)\nworld"),
        ["--prompt", "hello; $(echo nope)\nworld"]
    );
    unregister_owner(owner);
}

#[test]
fn registry_size_limit_rejects_insertions_and_replacements_atomically() {
    let mut registry = Registry::new();
    let mut descriptor = fixture("provider-size-0");
    descriptor.hooks.push(AgentHookArtifact {
        path: "plugin/hook.js".into(),
        marker: "owned".into(),
        content: format!("// owned\n{}", "x".repeat(1024 * 1024 - 2048)),
        ..Default::default()
    });
    for index in 0..8 {
        let mut next = descriptor.clone();
        next.kind = format!("provider-size-{index}");
        next.executable = next.kind.clone();
        next.validate().unwrap();
        insert(&mut registry, 9, next).unwrap();
    }
    let original = Arc::clone(&registry["provider-size-0"].1);
    let mut replacement = original.as_ref().clone();
    let mut extra_hook = replacement.hooks[0].clone();
    extra_hook.path = "plugin/other.js".into();
    replacement.hooks.push(extra_hook);
    replacement.validate().unwrap();
    assert!(insert(&mut registry, 9, replacement)
        .unwrap_err()
        .contains("8 MiB"));
    assert!(Arc::ptr_eq(&registry["provider-size-0"].1, &original));
    descriptor.kind = "provider-size-9".into();
    descriptor.executable = descriptor.kind.clone();
    assert!(insert(&mut registry, 9, descriptor).is_err());
    assert_eq!(registry.len(), 8);
}

#[test]
fn clear_key_defaults_and_overrides_are_validated() {
    let input: AgentInput = serde_json::from_str("{}").unwrap();
    assert_eq!(input.clear_key, "Ctrl c");
    let mut descriptor = fixture("provider-clear-test");
    descriptor.input = Some(input);
    descriptor.validate().unwrap();
    descriptor.input.as_mut().unwrap().clear_key = "Ctrl u".into();
    descriptor.validate().unwrap();
    descriptor.input.as_mut().unwrap().clear_key = "not a key".into();
    assert!(descriptor.validate().is_err());
}

fn templates(value: serde_json::Value) -> AgentLaunch {
    serde_json::from_value(value).unwrap()
}

#[test]
fn provider_environment_choices_join_arguments_and_templates() {
    use crate::launch::options::{effort_options, permission_modes};
    let mut descriptor = fixture("provider-test-env");
    let json = serde_json::to_value(&descriptor).unwrap();
    for field in ["model_env", "effort_env", "permission_env"] {
        assert!(json["launch"].get(field).is_none(), "{field}");
    }
    descriptor.launch = templates(serde_json::json!({
        "efforts": {"high": ["--high"]},
        "effort_env": {"high": {"EFFORT": "h"}, "low": {"EFFORT": "{value}"}},
        "permissions": {"ask": ["--ask"]},
        "permission_env": {"skip": {"ASK": "0"}},
        "permission_descriptions": {"ask": "Asks", "skip": "Never asks"}
    }));
    descriptor.validate().unwrap();
    with_snapshot(std::slice::from_ref(&descriptor), || {
        assert_eq!(effort_options(&descriptor.kind), ["high", "low"]);
        assert_eq!(permission_modes(&descriptor.kind), ["ask", "skip"]);
    });
    let json = serde_json::to_string(&descriptor).unwrap();
    let read: AgentProvider = serde_json::from_str(&json).unwrap();
    assert_eq!(read, descriptor);
    let mut older = descriptor.clone();
    older.launch.clear_environment();
    older.validate().unwrap();
    assert_eq!(
        older.launch.permission_descriptions,
        BTreeMap::from([("ask".to_owned(), "Asks".to_owned())])
    );
    // A description that never named a declared mode stays invalid.
    let mut unknown = descriptor.clone();
    let descriptions = &mut unknown.launch.permission_descriptions;
    descriptions.insert("other".into(), "Undeclared".into());
    unknown.launch.clear_environment();
    assert!(unknown.validate().unwrap_err().contains("description"));
    descriptor.launch.permission_env.clear();
    assert!(descriptor.validate().unwrap_err().contains("description"));
}

#[test]
fn provider_environment_rejects_unsafe_and_ambiguous_templates() {
    let check = |launch: serde_json::Value| {
        let mut descriptor = fixture("provider-test-env-limits");
        descriptor.launch = templates(launch);
        descriptor.validate()
    };
    let model = |name: &str, value: &str| check(serde_json::json!({"model_env": {name: value}}));
    model("MODEL_2", "a={value} b").unwrap();
    model(&"N".repeat(128), &"v".repeat(8192)).unwrap();
    for name in ["", "2MODEL", "MO-DEL", "MODEL=x", "MO\0DEL", "MODÈL"] {
        assert!(model(name, "x").unwrap_err().contains("invalid"), "{name}");
    }
    assert!(model(&"N".repeat(129), "x")
        .unwrap_err()
        .contains("invalid"));
    for name in ["YINZ_AGENT_PANE", "HOME", "PATH", "CARGO_TARGET_DIR"] {
        assert!(model(name, "x").unwrap_err().contains("reserved"), "{name}");
    }
    for value in ["a\0b", &"v".repeat(8193)] {
        assert!(model("MODEL", value).unwrap_err().contains("NUL"));
    }
    let many = |count: usize| {
        let vars: BTreeMap<_, _> = (0..count).map(|n| (format!("V{n}"), "x")).collect();
        check(serde_json::json!({"effort_env": {"high": vars}}))
    };
    many(64).unwrap();
    assert!(many(65).unwrap_err().contains("more than 64"));
    // Choices of one option may share a variable. Different options may not.
    check(serde_json::json!({"effort_env": {"a": {"E": "1"}, "b": {"E": "2"}}})).unwrap();
    for launch in [
        serde_json::json!({"model_env": {"E": "1"}, "effort_env": {"b": {"E": "2"}}}),
        serde_json::json!({"model_env": {"E": "1"}, "permission_env": {"b": {"E": "2"}}}),
        serde_json::json!({"effort_env": {"a": {"E": "1"}}, "permission_env": {"b": {"E": "2"}}}),
    ] {
        assert!(check(launch).unwrap_err().contains("declared for both"));
    }
}

#[test]
fn command_declarations_are_optional_validated_and_omitted_when_unset() {
    let mut descriptor = fixture("provider-test-commands");
    descriptor.input = Some(AgentInput::default());
    let plain = descriptor.clone();
    let json = serde_json::to_value(&descriptor).unwrap();
    for field in ["slash_commands", "reset_command"] {
        assert!(json["input"].get(field).is_none(), "{field}");
    }
    assert!(!descriptor.has_negotiated_fields());

    let declare = |command: &str| {
        let mut descriptor = plain.clone();
        descriptor.input = serde_json::from_value(serde_json::json!({
            "slash_commands": true, "reset_command": command
        }))
        .unwrap();
        descriptor
    };
    for command in ["/new", "/session new", &format!("/{}", "n".repeat(127))] {
        let mut descriptor = declare(command);
        descriptor.validate().unwrap();
        let json = serde_json::to_string(&descriptor).unwrap();
        assert_eq!(
            serde_json::from_str::<AgentProvider>(&json).unwrap(),
            descriptor
        );
        assert!(descriptor.has_negotiated_fields());
        descriptor.clear_negotiated_fields();
        assert_eq!(descriptor, plain);
    }
    // The web app recognizes a command by its slash, so a reset without one would bypass it.
    for command in [
        "",
        "/",
        "/ new",
        "new",
        ":new",
        " /new",
        "/new ",
        "/new\n",
        "/a\tb",
        &format!("/{}", "n".repeat(128)),
    ] {
        let error = declare(command).validate().unwrap_err();
        assert!(error.contains("reset command"), "{command:?}: {error}");
    }
}

#[test]
fn provider_mid_turn_input_is_optional_validated_and_omitted_when_unset() {
    let mut descriptor = fixture("provider-test-mid-turn");
    descriptor.input = Some(AgentInput::default());
    assert!(!descriptor.has_negotiated_fields());
    let json = serde_json::to_value(&descriptor).unwrap();
    for field in ["mid_turn", "clear_key_mid_turn"] {
        assert!(json["input"].get(field).is_none(), "{field}");
    }
    for (name, mode) in [
        ("joins", MidTurnInput::Joins),
        ("queued", MidTurnInput::Queued),
    ] {
        for clear in [false, true] {
            let input: AgentInput = serde_json::from_value(
                serde_json::json!({"mid_turn": name, "clear_key_mid_turn": clear}),
            )
            .unwrap();
            assert_eq!(
                (input.mid_turn, input.clear_key_mid_turn),
                (Some(mode), clear)
            );
            descriptor.input = Some(input);
            descriptor.validate().unwrap();
            assert!(descriptor.has_negotiated_fields());
            let json = serde_json::to_string(&descriptor).unwrap();
            assert_eq!(
                serde_json::from_str::<AgentProvider>(&json).unwrap(),
                descriptor
            );
        }
    }
    descriptor.input.as_mut().unwrap().mid_turn = None;
    let error = descriptor.validate().unwrap_err();
    assert!(error.contains("requires mid_turn"), "{error}");
    descriptor.clear_negotiated_fields();
    assert_eq!(descriptor.input, Some(AgentInput::default()));
    assert!(serde_json::from_str::<AgentInput>(r#"{"mid_turn":"both"}"#).is_err());
}
