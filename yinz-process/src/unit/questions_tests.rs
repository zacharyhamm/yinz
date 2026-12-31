use super::*;

fn group(multiple: bool) -> Value {
    json!([{"id":"color","header":"Color","question":"Which color?","options":[
        {"label":"Red","description":"warm"},{"label":"Blue","description":"cool"}
    ],"multiSelect":multiple,"isSecret":true}])
}

#[test]
fn answers_use_native_question_identity_and_cardinality() {
    let mut choice = Answer {
        id: "Which color?".into(),
        choices: vec![0, 1],
        text: None,
    };
    let claude = parse("claude", &group(true)).unwrap();
    assert_eq!(
        encode_answers(Some("claude"), &claude, std::slice::from_ref(&choice)).unwrap(),
        json!({"Which color?":"Red, Blue"})
    );
    let codex = parse("codex", &group(true)).unwrap();
    assert!(codex[0].secret);
    choice.id = "color".into();
    assert!(encode_answers(Some("codex"), &codex, std::slice::from_ref(&choice)).is_none());
    choice.choices = vec![1];
    assert_eq!(
        encode_answers(Some("codex"), &codex, std::slice::from_ref(&choice)).unwrap(),
        json!({"color":{"answers":["Blue"]}})
    );
    let mut custom = codex.clone();
    custom[0].custom = true;
    for (choices, text) in [(vec![1, 1], None), (vec![], None), (vec![1], Some(" \t"))] {
        choice.choices = choices;
        choice.text = text.map(str::to_owned);
        assert!(!choice.valid_shape());
        assert!(encode_answers(Some("codex"), &custom, std::slice::from_ref(&choice)).is_none());
    }
}

#[test]
fn codex_custom_text_is_a_user_note_even_when_it_matches_an_option() {
    let mut raw = group(false);
    raw[0]["isOther"] = json!(true);
    raw.as_array_mut().unwrap().push(json!({
        "id":"details","header":"Details","question":"Any details?"
    }));
    let questions = parse("codex", &raw).unwrap();
    let mut answers = [
        Answer {
            id: "color".into(),
            choices: vec![],
            text: Some("Blue".into()),
        },
        Answer {
            id: "details".into(),
            choices: vec![],
            text: Some("  first line\nsecond line  ".into()),
        },
    ];
    let mut expected = json!({
        "color":{"answers":["user_note: Blue"]},
        "details":{"answers":["user_note:   first line\nsecond line  "]}
    });
    assert_eq!(
        encode_answers(Some("codex"), &questions, &answers),
        Some(expected.clone())
    );
    answers[0].choices = vec![1];
    answers[0].text = None;
    expected["color"] = json!({"answers":["Blue"]});
    assert_eq!(
        encode_answers(Some("codex"), &questions, &answers),
        Some(expected)
    );
}

#[test]
fn registration_limit_preserves_existing_questions_and_releases_slots() {
    let mut registry = QuestionRegistry::default();
    let register = |registry: &mut QuestionRegistry| {
        let (provider, client) = UnixStream::pair().unwrap();
        let token = uuid::Uuid::new_v4().to_string();
        let result = registry.handle(
            QuestionRequest::Register {
                kind: "codex".into(),
                conversation: "session".into(),
                token: token.clone(),
                questions: parse("codex", &group(false)).unwrap(),
                permission: None,
            },
            client,
            Some(ProcessId::new(std::process::id())),
        );
        (provider, token, result)
    };
    let mut providers = Vec::new();
    for _ in 0..MAX_REGISTRATIONS {
        let (provider, token, result) = register(&mut registry);
        result.unwrap();
        providers.push((provider, token));
    }
    assert!(register(&mut registry).2.is_err());
    assert_eq!(registry.len(), MAX_REGISTRATIONS);
    let (mut reader, writer) = UnixStream::pair().unwrap();
    registry
        .handle(
            QuestionRequest::Query {
                kind: "codex".into(),
                conversation: "session".into(),
                submission: None,
                include_permissions: false,
            },
            writer,
            None,
        )
        .unwrap();
    assert_eq!(
        read_msg::<Value, _>(&mut reader).unwrap().unwrap()["token"],
        providers[0].1
    );
    registry.retire(0);
    register(&mut registry).2.unwrap();
}

fn hook_group() -> Vec<Question> {
    hook_questions(
        json!({"questions":[
            {"id":"color","question":"Which color?","options":[{"label":"Red"},{"label":"Blue"}],
             "multiple":true,"custom":true},
            {"id":"why","question":"Why?"}
        ]})
        .to_string()
        .as_bytes(),
    )
    .unwrap()
}

fn answer(id: &str, choices: &[usize], text: Option<&str>) -> Answer {
    Answer {
        id: id.into(),
        choices: choices.to_vec(),
        text: text.map(str::to_owned),
    }
}

#[test]
fn hook_question_answers_keep_choices_and_text_apart_for_any_kind() {
    let questions = hook_group();
    assert!(!questions[0].secret && questions[0].header.is_empty());
    assert!(questions[1].custom, "a question without options takes text");
    let answers = [
        answer("color", &[0, 1], Some("Green, too")),
        answer("why", &[], Some("Because")),
    ];
    assert_eq!(
        encode_answers(None, &questions, &answers).unwrap(),
        json!({
            "color":{"choices":["Red","Blue"],"text":"Green, too"},
            "why":{"choices":[],"text":"Because"}
        })
    );
    let mut single = questions.clone();
    single[0].multiple = false;
    assert!(encode_answers(None, &single, &answers).is_none());
    single[0].multiple = true;
    single[0].custom = false;
    assert!(encode_answers(None, &single, &answers).is_none());
    assert!(encode_answers(None, &questions, &answers[..1]).is_none());
}

#[test]
fn hook_question_input_is_checked_before_it_is_registered() {
    for input in [
        "",
        "[]",
        r#"{"questions":[{"id":"a"}]}"#,
        r#"{"questions":[{"id":"a","question":"?","typo":true}]}"#,
    ] {
        assert!(hook_questions(input.as_bytes()).is_err(), "{input}");
    }
    let long = "x".repeat(LIMIT + 1);
    assert!(format!("{:#}", hook_questions(long.as_bytes()).unwrap_err()).contains("64 KiB"));

    let good = HookQuestion::new("my-agent", "conversation", hook_group());
    good.check().unwrap();
    let refused = |change: &dyn Fn(&mut HookQuestion)| {
        let mut question = good.clone();
        change(&mut question);
        question.check().unwrap_err()
    };
    assert!(refused(&|q| q.kind = "My Agent".into()).contains("kind"));
    assert!(refused(&|q| q.conversation = " ".into()).contains("conversation"));
    assert!(refused(&|q| q.token = "token".into()).contains("token"));
    assert!(refused(&|q| q.questions.clear()).contains("empty"));
    assert!(refused(&|q| q.questions[1].id = "color".into()).contains("ID"));
    assert!(refused(&|q| q.questions[0].question = " ".into()).contains("text"));
    assert!(refused(&|q| q.questions[1].custom = false).contains("options"));
    assert!(refused(&|q| q.questions[0].question = "x".repeat(LIMIT)).contains("64 KiB"));
}

#[test]
fn hook_question_is_answered_once_and_only_for_its_own_conversation() {
    let mut registry = QuestionRegistry::<()>::default();
    let question = HookQuestion::new("my-agent", "conversation", hook_group());
    let token = question.token.clone();
    assert!(registry.open(question, ()).is_ok());
    let submit = |registry: &mut QuestionRegistry<()>,
                  kind: &str,
                  conversation: &str,
                  token: &str,
                  answers| {
        let submission = PromptSubmission::Question(Submission {
            token: token.into(),
            answers,
        });
        registry
            .route(kind, conversation, Some(submission), true)
            .unwrap()
    };
    let good = || {
        vec![
            answer("color", &[1], None),
            answer("why", &[], Some("Because")),
        ]
    };
    for (kind, conversation, token) in [
        ("claude", "conversation", token.as_str()),
        ("my-agent", "replacement", token.as_str()),
        ("my-agent", "conversation", "another"),
    ] {
        let Routed::Reply(reply) = submit(&mut registry, kind, conversation, token, good()) else {
            panic!("accepted {kind} {conversation} {token}");
        };
        assert!(reply["error"].is_string());
    }
    for answers in [
        vec![],
        vec![
            answer("color", &[1], None),
            answer("why", &[], Some(&"x".repeat(LIMIT))),
        ],
    ] {
        let Routed::Reply(reply) =
            submit(&mut registry, "my-agent", "conversation", &token, answers)
        else {
            panic!("accepted an invalid answer");
        };
        assert_eq!(reply, json!({"invalid":true}));
    }
    assert!(matches!(
        submit(&mut registry, "my-agent", "conversation", &token, good()),
        Routed::Accepted { answer, .. } if answer["color"]["choices"] == json!(["Blue"])
    ));
    let Routed::Reply(reply) = submit(&mut registry, "my-agent", "conversation", &token, good())
    else {
        panic!("accepted a second answer");
    };
    assert!(reply["error"].is_string());
}

#[test]
fn hook_question_wait_tells_an_answer_from_a_withdrawal() {
    let (mut hook, mut owner) = UnixStream::pair().unwrap();
    owner
        .write_all(br#"{"a":{"choices":["Red"],"text":null}}"#)
        .unwrap();
    owner.shutdown(std::net::Shutdown::Write).unwrap();
    assert_eq!(
        wait_for_answer(&mut hook, || true).unwrap().unwrap()["a"]["choices"],
        json!(["Red"])
    );
    for partial in ["", r#"{"a":"#] {
        let (mut hook, mut owner) = UnixStream::pair().unwrap();
        owner.write_all(partial.as_bytes()).unwrap();
        drop(owner);
        assert_eq!(wait_for_answer(&mut hook, || true).unwrap(), None);
    }
    // Nobody answers, and the hook has gone.
    let (mut hook, _owner) = UnixStream::pair().unwrap();
    assert_eq!(wait_for_answer(&mut hook, || false).unwrap(), None);
}

#[test]
fn hook_question_outside_a_pane_is_unavailable() {
    let mut output = Vec::new();
    let outcome = ask_from_hook(
        Path::new("/nonexistent"),
        None,
        "my-agent",
        "conversation",
        &b"{}"[..],
        &mut output,
    )
    .unwrap();
    assert!(matches!(outcome, HookOutcome::Unavailable { .. }));
    let printed: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(printed["outcome"], "unavailable");
    assert!(printed["message"].as_str().unwrap().contains("pane"));
    assert_eq!(output.last(), Some(&b'\n'));
}

fn tool_request() -> HookQuestion {
    HookQuestion::for_tool(
        "my-agent",
        "conversation",
        "Bash".into(),
        json!({"command":"ls"}),
    )
}

#[test]
fn hook_permission_is_for_one_tool_that_can_be_shown_in_full() {
    let good = tool_request();
    good.check().unwrap();
    let refused = |permission: PermissionPrompt| {
        let mut request = good.clone();
        request.permission = Some(permission);
        request.check().unwrap_err()
    };
    let tool = |name: &str, input| PermissionPrompt::Tool {
        name: name.into(),
        input,
    };
    for name in ["", " ", "Ba\nsh"] {
        assert!(refused(tool(name, json!({}))).contains("name"), "{name:?}");
    }
    assert!(refused(tool("Bash", json!("x".repeat(LIMIT)))).contains("64 KiB"));
    assert!(refused(PermissionPrompt::Plan { plan: "1".into() }).contains("tool"));
    let mut mixed = good.clone();
    mixed.questions = hook_group();
    assert!(mixed.check().unwrap_err().contains("questions"));
    let mut long = good.clone();
    long.conversation = "x".repeat(LIMIT);
    assert_eq!(long.check().unwrap_err(), PERMISSION_TOO_LARGE);
}

#[test]
fn permission_decision_applies_once_and_only_to_the_request_it_names() {
    let mut registry = QuestionRegistry::<()>::default();
    let [first, second] = [(); 2].map(|()| tool_request());
    let question = HookQuestion::new("my-agent", "conversation", hook_group());
    let tokens = [&first, &second, &question].map(|request| request.token.clone());
    for request in [first, second, question] {
        assert!(registry.open(request, ()).is_ok());
    }
    let allow = |token: &str| {
        PromptSubmission::Permission(PermissionSubmission {
            token: token.into(),
            decision: PermissionDecision::Allow,
        })
    };
    // A web app that does not know permissions is shown the question behind them.
    let mut look = |include| match registry.route("my-agent", "conversation", None, include) {
        Ok(Routed::Reply(reply)) => reply,
        _ => panic!("a lookup was accepted"),
    };
    assert_eq!(look(false)["token"], tokens[2]);
    assert_eq!(
        look(true),
        json!({"token":tokens[0],"permission":{"kind":"tool","name":"Bash","input":{"command":"ls"}}})
    );
    let mut refused = |kind: &str, conversation: &str, submission| match registry.route(
        kind,
        conversation,
        Some(submission),
        true,
    ) {
        Ok(Routed::Reply(reply)) => reply,
        _ => panic!("accepted for {kind} {conversation}"),
    };
    assert!(refused("claude", "conversation", allow(&tokens[0]))["error"].is_string());
    assert!(refused("my-agent", "replacement", allow(&tokens[0]))["error"].is_string());
    assert!(refused("my-agent", "conversation", allow("another"))["error"].is_string());
    let answers = PromptSubmission::Question(Submission {
        token: tokens[0].clone(),
        answers: vec![answer("color", &[0], None)],
    });
    for mismatched in [answers, allow(&tokens[2])] {
        assert_eq!(
            refused("my-agent", "conversation", mismatched),
            json!({"invalid":true})
        );
    }
    let accepted = registry.route("my-agent", "conversation", Some(allow(&tokens[0])), true);
    assert!(matches!(
        accepted,
        Ok(Routed::Accepted { token, answer, .. }) if token == tokens[0] && answer == json!("allow")
    ));
    let repeated = registry.route("my-agent", "conversation", Some(allow(&tokens[0])), true);
    assert!(matches!(repeated, Ok(Routed::Reply(reply)) if reply["error"].is_string()));
    assert_eq!(registry.len(), 2, "the other requests stay open");
}

#[test]
fn native_permission_is_registered_for_any_kind_but_a_plan_only_for_claude() {
    let register = |kind: &str, permission| {
        let (_provider, client) = UnixStream::pair().unwrap();
        QuestionRegistry::default().handle(
            QuestionRequest::Register {
                kind: kind.into(),
                conversation: "session".into(),
                token: uuid::Uuid::new_v4().to_string(),
                questions: vec![],
                permission: Some(permission),
            },
            client,
            Some(ProcessId::new(std::process::id())),
        )
    };
    let tool = || PermissionPrompt::Tool {
        name: "Bash".into(),
        input: json!({}),
    };
    let plan = || PermissionPrompt::Plan { plan: "1".into() };
    register("claude", tool()).unwrap();
    register("claude", plan()).unwrap();
    register("my-agent", tool()).unwrap();
    assert!(register("my-agent", plan()).is_err());
}

/// Run `yinz agent permission` against `owner`, which gets the connection to a socket at `path`.
fn permission_from(
    sockets: &Path,
    path: &Path,
    route: HookRoute,
    owner: impl FnOnce(UnixStream) + Send,
) -> (HookOutcome, Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
    let mut printed = Vec::new();
    let outcome = std::thread::scope(|scope| {
        scope.spawn(|| owner(listener.accept().unwrap().0));
        request_permission_from_hook(
            sockets,
            Some(route),
            "my-agent",
            "conversation",
            &br#"{"tool":"Bash","input":{"command":"ls"}}"#[..],
            &mut printed,
        )
        .unwrap()
    });
    (outcome, serde_json::from_slice(&printed).unwrap())
}

#[test]
fn permission_hook_is_allowed_only_by_an_explicit_and_complete_allow() {
    let withdrawn = || HookOutcome::Withdrawn;
    for (reply, expected) in [
        (r#""allow""#, HookOutcome::Allowed),
        (r#""deny""#, HookOutcome::Denied),
        ("", withdrawn()),
        (r#""allow"#, withdrawn()),
        (r#""allow" "allow""#, withdrawn()),
        (r#""Allow""#, withdrawn()),
        ("true", withdrawn()),
        (r#"{"allow":null}"#, withdrawn()),
        (r#"{"q":{"choices":["allow"],"text":null}}"#, withdrawn()),
    ] {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let reference = "0123456789ab";
        let path = protocol::socket_path(dir.path(), &SupervisorId::new(reference));
        let route = HookRoute::Supervisor {
            reference: reference.into(),
        };
        let (outcome, printed) = permission_from(dir.path(), &path, route, |mut hook| {
            let request = read_msg::<Value, _>(&mut hook).unwrap().unwrap();
            assert_eq!(
                request["Question"]["OpenPermission"]["permission"]["name"],
                "Bash"
            );
            write_msg(&mut hook, &OpenReply::Registered).unwrap();
            hook.write_all(reply.as_bytes()).unwrap();
            hook.shutdown(std::net::Shutdown::Write).unwrap();
            // Only a decision is confirmed.
            let mut ack = String::new();
            let _ = hook.read_to_string(&mut ack);
            let decided = reply == r#""allow""# || reply == r#""deny""#;
            assert_eq!(ack, if decided { "true" } else { "" }, "{reply}");
        });
        assert_eq!(outcome, expected, "{reply}");
        assert_eq!(printed, serde_json::to_value(&expected).unwrap());
    }
}

#[test]
fn permission_hook_is_unavailable_where_only_questions_are_known() {
    use crate::pty_host::remote::{
        broker::broker_socket_path,
        protocol::{read_frame, write_control, BrokerToServerMsg, REMOTE_PROTOCOL_VERSION},
    };
    let check = |(outcome, printed): (HookOutcome, Value)| {
        assert!(matches!(outcome, HookOutcome::Unavailable { .. }));
        let message = printed["message"].as_str().unwrap();
        assert!(message.contains("permission requests"), "{message}");
    };
    // A supervisor hangs up on a message that it cannot read.
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let reference = "0123456789ab";
    let path = protocol::socket_path(dir.path(), &SupervisorId::new(reference));
    let route = HookRoute::Supervisor {
        reference: reference.into(),
    };
    check(permission_from(dir.path(), &path, route, |mut hook| {
        read_msg::<Value, _>(&mut hook).unwrap();
    }));

    // A broker says what it knows, and is not sent the request.
    let path = broker_socket_path(dir.path());
    let route = HookRoute::Broker {
        token: "pane".into(),
    };
    check(permission_from(dir.path(), &path, route, |mut hook| {
        read_frame(&mut hook).unwrap().unwrap();
        let ack = BrokerToServerMsg::HelloAck {
            protocol_version: REMOTE_PROTOCOL_VERSION,
            yinz_version: "old".into(),
            checks_holders: true,
            windows_input: true,
            questions: true,
            permissions: false,
        };
        write_control(&mut hook, &ack).unwrap();
        assert!(read_frame(&mut hook).unwrap().is_none());
    }));
}

#[test]
fn permission_hook_input_must_name_the_tool_and_its_input() {
    for input in [
        "",
        "{}",
        r#"{"tool":"Bash"}"#,
        r#"{"tool":"Bash","input":{},"typo":1}"#,
    ] {
        let outcome = request_permission_from_hook(
            Path::new("/nonexistent"),
            Some(HookRoute::Supervisor {
                reference: "0123456789ab".into(),
            }),
            "my-agent",
            "conversation",
            input.as_bytes(),
            Vec::new(),
        )
        .unwrap();
        assert!(
            matches!(&outcome, HookOutcome::Unavailable { message } if message.contains("invalid permission request")),
            "{input}: {outcome:?}"
        );
    }
}

#[test]
fn permission_hook_input_that_would_be_shown_differently_is_refused() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let reference = "0123456789ab";
    let path = protocol::socket_path(dir.path(), &SupervisorId::new(reference));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let supervisor = std::os::unix::net::UnixListener::bind(&path).unwrap();
    supervisor.set_nonblocking(true).unwrap();
    for (input, named) in [
        (r#"{"command":"rm","command":"ls"}"#, r#""command""#),
        (r#"[{"a":{"b":1,"c":2,"b":1}}]"#, r#""b""#),
        (r#"{"key":1,"k\u0065y":2}"#, r#""key""#),
        (
            r#"{"$serde_json::private::RawValue":"{\"command\":\"ls\"}"}"#,
            r#""$serde_json::private::RawValue""#,
        ),
        (
            r#"[{"a":{"$serde_json::private\u003a:RawValue":"not JSON","b":1}}]"#,
            r#""$serde_json::private::RawValue""#,
        ),
        ("18446744073709551616", "18446744073709551616"),
        ("[-9223372036854775809]", "-9223372036854775809"),
        (
            r#"{"\"":"\\","n":0.1000000000000000055}"#,
            "0.1000000000000000055",
        ),
        ("1e400", "1e400"),
        ("1E-400", "1E-400"),
        ("1e-99999999999999999999", "1e-99999999999999999999"),
    ] {
        let outcome = request_permission_from_hook(
            dir.path(),
            Some(HookRoute::Supervisor {
                reference: reference.into(),
            }),
            "my-agent",
            "conversation",
            format!(r#"{{"tool":"Bash","input":{input}}}"#).as_bytes(),
            Vec::new(),
        )
        .unwrap();
        assert!(
            matches!(&outcome, HookOutcome::Unavailable { message } if message.contains(named)),
            "{input}: {outcome:?}"
        );
        assert_eq!(
            supervisor.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "{input} reached the supervisor"
        );
    }
}

#[test]
fn permission_hook_input_may_spell_a_number_or_text_in_another_way() {
    for input in [
        "[0, -0, 0.0, 0e99999, 1.10, 1e3, 1E+3, 100e-2, 0.1, 1.5e300, 5e-324]",
        "[18446744073709551615, -9223372036854775808, 9007199254740993]",
        r#"{"a":{"id":1},"b":{"id":1},"A":"18446744073709551616 \" 1e400","c":[true,null]}"#,
    ] {
        let tool = hook_tool(format!(r#"{{"tool":"Bash","input":{input}}}"#).as_bytes()).unwrap();
        assert_eq!(tool.input, serde_json::from_str::<Value>(input).unwrap());
    }
}
