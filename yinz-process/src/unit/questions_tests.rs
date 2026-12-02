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
        encode_answers("codex", &codex, &[choice]).unwrap(),
        json!({"color":{"answers":["Blue"]}})
    );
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
