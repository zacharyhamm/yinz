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
