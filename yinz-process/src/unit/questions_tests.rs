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
        encode_answers("claude", &claude, std::slice::from_ref(&choice)).unwrap(),
        json!({"Which color?":"Red, Blue"})
    );
    let codex = parse("codex", &group(true)).unwrap();
    assert!(codex[0].secret);
    choice.id = "color".into();
    assert!(encode_answers("codex", &codex, std::slice::from_ref(&choice)).is_none());
    choice.choices = vec![1];
    assert_eq!(
        encode_answers("codex", &codex, std::slice::from_ref(&choice)).unwrap(),
        json!({"color":{"answers":["Blue"]}})
    );
    let mut custom = codex.clone();
    custom[0].custom = true;
    for (choices, text) in [(vec![1, 1], None), (vec![], None), (vec![1], Some(" \t"))] {
        choice.choices = choices;
        choice.text = text.map(str::to_owned);
        assert!(!choice.valid_shape());
        assert!(encode_answers("codex", &custom, std::slice::from_ref(&choice)).is_none());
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
        encode_answers("codex", &questions, &answers),
        Some(expected.clone())
    );
    answers[0].choices = vec![1];
    answers[0].text = None;
    expected["color"] = json!({"answers":["Blue"]});
    assert_eq!(
        encode_answers("codex", &questions, &answers),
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
        )
        .unwrap();
    assert_eq!(
        read_msg::<Value, _>(&mut reader).unwrap().unwrap()["token"],
        providers[0].1
    );
    registry.retire(0);
    register(&mut registry).2.unwrap();
}
