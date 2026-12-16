use super::*;
use yinz_plugin_sdk::{
    protocol::encode_command,
    testing::{parent, Harness},
    types::data::FileMetadata,
    Actor, Event, Plugin,
};

#[derive(Default)]
struct Tip {
    choice: Option<(usize, usize)>,
    selected: String,
}

impl Plugin for Tip {
    fn update(&mut self, _: Event, host: &mut Host<'_>) -> bool {
        self.selected = cached_tip(host, |len| {
            let (expected, index) = self.choice.take().expect("unexpected tip choice");
            assert_eq!(len, expected);
            index
        });
        false
    }
}

fn cache_case(
    source: Option<&[u8]>,
    choice: Option<(usize, usize)>,
    expected: &str,
    counts: Option<Value>,
    failure: Option<&str>,
) {
    use PluginCommand::*;
    let mut harness = Harness::start(
        Tip {
            choice,
            ..Default::default()
        },
        parent(),
    )
    .unwrap();
    let mut expect = |command, reply| {
        let command = encode_command(command).unwrap();
        let tag = command
            .as_str()
            .unwrap_or_else(|| command.as_object().unwrap().keys().next().unwrap());
        let fails = failure == Some(tag);
        harness.expect_raw(
            command,
            if fails {
                Err("scripted host failure".into())
            } else {
                Ok(reply)
            },
        );
        !fails
    };
    let metadata = source.map(|bytes| FileMetadata {
        is_file: true,
        len: bytes.len() as u64,
        ..Default::default()
    });
    let ok = expect(
        FsMetadata {
            path: CACHE_PATH.into(),
            follow_symlinks: false,
        },
        json!(metadata),
    ) && source.is_none_or(|bytes| {
        expect(
            FsRead {
                path: CACHE_PATH.into(),
                max_bytes: None,
                offset: None,
            },
            json!(bytes),
        )
    }) && expect(GetYinzVersion, json!("test"));
    if ok && let Some(counts) = counts {
        let contents =
            serde_json::to_vec(&json!({"yinz_version":"test","cached_data":counts})).unwrap();
        expect(
            FsWrite {
                path: CACHE_PATH.into(),
                contents,
                append: false,
                create_dirs: false,
            },
            json!(true),
        );
    }
    harness
        .update(
            Actor {
                id: 1,
                generation: None,
            },
            Event::InputReceived,
        )
        .unwrap();
    harness.verify().unwrap();
    assert_eq!(harness.plugin().selected, expected);
    assert!(harness.plugin().choice.is_none(), "chooser was not called");
}

#[test]
fn cache_initializes_absent_empty_and_valid_old_counts() {
    let initial = Value::Object(
        TIP_NAMES
            .into_iter()
            .map(|name| (name.to_owned(), json!(if name == QUICKNAV { 2 } else { 1 })))
            .collect(),
    );
    for source in [
        None,
        Some(&b""[..]),
        Some(&br#"{"yinz_version":"old","cached_data":{"obsolete":3.0}}"#[..]),
        Some(&br#"{"yinz_version":"test","cached_data":{}}"#[..]),
    ] {
        cache_case(source, None, QUICKNAV, Some(initial.clone()), None);
    }
}

#[test]
fn cache_preserves_current_counts_and_selects_in_lexical_order_after_twenty() {
    cache_case(
        Some(br#"{"yinz_version":"test","cached_data":{"quicknav":20.0,"z":1.0,"a":9}}"#),
        None,
        QUICKNAV,
        Some(json!({"quicknav":21.0,"z":1.0,"a":9})),
        None,
    );
    cache_case(
        Some(br#"{"yinz_version":"test","cached_data":{"z":1.0,"quicknav":21,"a":9}}"#),
        Some((3, 2)),
        "z",
        Some(json!({"z":2.0,"quicknav":21,"a":9})),
        None,
    );
    cache_case(
        Some(br#"{"yinz_version":"test","cached_data":{"z":9007199254740991,"quicknav":21}}"#),
        Some((2, 1)),
        "z",
        Some(json!({"z":9007199254740992_u64,"quicknav":21})),
        None,
    );
    cache_case(
        Some(b"{\"yinz_version\":\"test\",\"cached_data\":{\"\xff\":1}}"),
        None,
        QUICKNAV,
        Some(json!({"�":1,"quicknav":1})),
        None,
    );
}

#[test]
fn cache_falls_back_for_invalid_data_chooser_and_host_errors() {
    for source in [
        &b" "[..],
        br#"{"yinz_version":null,"cached_data":{}}"#,
        br#"{"yinz_version":"old","cached_data":[]}"#,
        br#"{"yinz_version":"old","cached_data":{"quicknav":-1}}"#,
        br#"{"yinz_version":"test","cached_data":{"other":1.25}}"#,
        br#"{"yinz_version":"test","cached_data":{"other":9007199254740992}}"#,
        br#"{"yinz_version":"test","cached_data":{"other":"1"}}"#,
    ] {
        cache_case(Some(source), None, QUICKNAV, None, None);
    }
    let source = br#"{"yinz_version":"test","cached_data":{"z":1,"quicknav":21}}"#;
    cache_case(Some(source), Some((2, 2)), QUICKNAV, None, None);
    for failure in ["FsMetadata", "FsRead", "GetYinzVersion"] {
        cache_case(Some(source), None, QUICKNAV, None, Some(failure));
    }
    cache_case(
        Some(source),
        Some((2, 1)),
        QUICKNAV,
        Some(json!({"z":2,"quicknav":21})),
        Some("FsWrite"),
    );
}

#[test]
fn cache_checks_full_input_depth_and_visits_before_discarding_extra_fields() {
    let with_ignored = |ignored| {
        format!(r#"{{"yinz_version":"test","cached_data":{{"quicknav":20}},"ignored":{ignored}}}"#)
    };
    for depth in [63, 64] {
        let source = with_ignored(format!("{}0{}", "[".repeat(depth), "]".repeat(depth)));
        cache_case(
            Some(source.as_bytes()),
            None,
            QUICKNAV,
            (depth == 63).then(|| json!({"quicknav":21})),
            None,
        );
    }
    for strings in [2_097_147, 2_097_148] {
        let source = with_ignored(format!("[{}\"\"]", "\"\",".repeat(strings - 1)));
        cache_case(
            Some(source.as_bytes()),
            None,
            QUICKNAV,
            (strings == 2_097_147).then(|| json!({"quicknav":21})),
            None,
        );
    }
}

#[test]
fn cache_checks_output_visits_after_inserting_quicknav() {
    for entries in [49_996, 49_997] {
        let mut counts: Map<_, _> = (0..entries)
            .map(|i| (format!("extra{i:05}"), json!(1)))
            .collect();
        let source = json!({"yinz_version":"test","cached_data":counts}).to_string();
        counts.insert(QUICKNAV.into(), json!(1));
        cache_case(
            Some(source.as_bytes()),
            None,
            QUICKNAV,
            (entries == 49_996).then_some(Value::Object(counts)),
            None,
        );
    }
}

#[test]
fn cache_checks_encoded_write_bytes_after_increment() {
    let overhead = r#"{"yinz_version":"test","cached_data":{"":1,"quicknav":21}}"#.len();
    for len in [4_194_292, 4_194_293] {
        let name = "x".repeat(len - overhead);
        let source =
            json!({"yinz_version":"test","cached_data":{(&name):1,"quicknav":20}}).to_string();
        let counts = (len == 4_194_292).then(|| json!({(&name):1,"quicknav":21}));
        cache_case(Some(source.as_bytes()), None, QUICKNAV, counts, None);
    }
}

#[test]
fn tip_forms_respect_every_width_boundary_and_unknown_names() {
    let mi = ModeInfo::default();
    for name in TIP_NAMES {
        let forms = tip_forms(&mi, name);
        let lengths = forms.each_ref().map(|form| sanitize(form).len());
        assert!(
            lengths[0] > lengths[1] && lengths[1] > lengths[2],
            "{name}: {lengths:?}"
        );
        for (i, len) in lengths.into_iter().enumerate() {
            assert_eq!(
                render_tip(&mi, name, len),
                (forms[i].clone(), len),
                "{name}"
            );
            let next = forms.get(i + 1).zip(lengths.get(i + 1));
            assert_eq!(
                render_tip(&mi, name, len - 1),
                next.map(|(s, n)| (s.clone(), *n)).unwrap_or_default()
            );
        }
    }
    assert_eq!(
        render_tip(&mi, "obsolete", 1000),
        render_tip(&mi, QUICKNAV, 1000)
    );
    assert!(render_tip(&mi, QUICKNAV, 1000)
        .0
        .contains("\x1b[1mUNBOUND\x1b[0m"));
    assert_eq!(render_tip(&mi, QUICKNAV, 0), (String::new(), 0));
}

#[test]
fn tip_forms_group_arrow_labels_and_measure_styled_unicode_in_bytes() {
    use Direction::{Left, Right};
    let key = |bare| KeyWithModifier::new(bare);
    let mut mi = ModeInfo {
        keybinds: vec![(
            InputMode::Normal,
            vec![
                (
                    key(BareKey::Char('界')).with_ctrl_modifier(),
                    vec![new_pane(None)],
                ),
                (
                    key(BareKey::Char('h')),
                    vec![Action::MoveFocus { direction: Left }],
                ),
                (
                    key(BareKey::Char('←')),
                    vec![Action::MoveFocus { direction: Left }],
                ),
                (
                    key(BareKey::Right),
                    vec![Action::MoveFocus { direction: Right }],
                ),
                (
                    key(BareKey::Char('=')).with_alt_modifier(),
                    vec![Action::Resize {
                        resize: ResizeKind::Increase,
                        direction: None,
                    }],
                ),
                (
                    key(BareKey::Char('+')).with_alt_modifier(),
                    vec![Action::Resize {
                        resize: ResizeKind::Increase,
                        direction: None,
                    }],
                ),
                (
                    key(BareKey::Char('-')).with_alt_modifier(),
                    vec![Action::Resize {
                        resize: ResizeKind::Decrease,
                        direction: None,
                    }],
                ),
            ],
        )],
        ..Default::default()
    };
    mi.style.colors.text_unselected.emphasis_2 = PaletteColor::Rgb((1, 2, 3));
    let expected = " QuickNav: Ctrl + <界> / <←→> or <h> / Alt + <+|->";
    let (part, len) = render_tip(&mi, QUICKNAV, expected.len());
    assert_eq!(sanitize(&part), expected);
    assert!(part.contains("\x1b[1;38;2;1;2;3m界\x1b[0m"));
    assert_eq!(len, expected.len());
    assert_eq!(render_tip(&mi, QUICKNAV, len - 1), (String::new(), 0));
}
