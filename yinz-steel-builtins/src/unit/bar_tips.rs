use crate::tests::{plugin_with_source, Host};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use yinz_plugin_sdk::Actor;
use yinz_steel::Runtime;
use yinz_types::data::ModeInfo;

const NAMES: [&str; 10] = [
    "quicknav",
    "floating_panes_mouse",
    "send_mouse_clicks_to_terminal",
    "move_focus_hjkl_tab_switch",
    "yinz_setup_check",
    "use_mouse",
    "sync_tab",
    "edit_scrollbuffer",
    "compact_layout",
    "move_tabs",
];

fn tips(cache: Option<String>) -> (Runtime, Arc<Mutex<Host>>) {
    let mut replies = BTreeMap::from([
        ("GetYinzVersion".into(), json!("test")),
        ("FsWrite".into(), json!(true)),
    ]);
    if let Some(cache) = cache {
        replies.insert("FsMetadata".into(), json!({}));
        replies.insert(
            "FsRead".into(),
            yinz_steel::binary::encode(cache.as_bytes()).unwrap(),
        );
    }
    plugin_with_source(
        "status-bar",
        "(require \"./bar/tips.scm\")",
        json!({}),
        replies,
        "",
    )
}

fn written(host: &Arc<Mutex<Host>>) -> Option<Value> {
    let commands = &host.lock().unwrap().commands;
    let write = commands
        .iter()
        .rev()
        .find_map(|command| command.get("FsWrite"))?;
    assert_eq!(write["path"], "/tmp/status-bar-tips.cache");
    assert_eq!(write["append"], false);
    assert_eq!(write["create_dirs"], false);
    let bytes: Vec<u8> = serde_json::from_value(write["contents"].clone()).unwrap();
    Some(serde_json::from_slice(&bytes).unwrap())
}

#[test]
fn missing_tip_cache_initializes_every_tip_and_prioritizes_quicknav() {
    let (mut runtime, host) = tips(None);
    assert_eq!(
        runtime.invoke("bar-cached-tip", vec![]).unwrap(),
        "quicknav"
    );
    let cache = written(&host).unwrap();
    assert_eq!(cache["yinz_version"], "test");
    assert_eq!(cache["cached_data"].as_object().unwrap().len(), NAMES.len());
    for name in NAMES {
        assert_eq!(
            cache["cached_data"][name],
            if name == "quicknav" { 2 } else { 1 }
        );
    }
    assert!(!host
        .lock()
        .unwrap()
        .commands
        .iter()
        .any(|command| command.get("FsRead").is_some()));
}

#[test]
fn cache_version_changes_reset_counts_and_existing_quicknav_reaches_threshold() {
    let old = json!({"yinz_version":"old", "cached_data":{"quicknav":999,"obsolete":4}});
    let (mut runtime, host) = tips(Some(old.to_string()));
    assert_eq!(
        runtime.invoke("bar-cached-tip", vec![]).unwrap(),
        "quicknav"
    );
    let cache = written(&host).unwrap();
    assert_eq!(cache["cached_data"]["quicknav"], 2);
    assert!(cache["cached_data"].get("obsolete").is_none());

    let current = json!({"yinz_version":"test", "cached_data":{"quicknav":20,"use_mouse":9}});
    let (mut runtime, host) = tips(Some(current.to_string()));
    assert_eq!(
        runtime.invoke("bar-cached-tip", vec![]).unwrap(),
        "quicknav"
    );
    assert_eq!(
        written(&host).unwrap()["cached_data"],
        json!({"quicknav":21,"use_mouse":9})
    );
}

#[test]
fn established_cache_selects_an_existing_tip_and_increments_only_its_count() {
    let counts: BTreeMap<_, _> = NAMES.into_iter().map(|name| (name, 21)).collect();
    let cache = json!({"yinz_version":"test", "cached_data":counts});
    let (mut runtime, host) = tips(Some(cache.to_string()));
    let selected = runtime.invoke("bar-cached-tip", vec![]).unwrap();
    let selected = selected.as_str().unwrap();
    assert!(NAMES.contains(&selected));
    let updated = written(&host).unwrap();
    for name in NAMES {
        assert_eq!(
            updated["cached_data"][name],
            if name == selected { 22 } else { 21 }
        );
    }
}

#[test]
fn corrupt_or_unavailable_cache_falls_back_without_overwriting_it() {
    for cache in [
        "{broken".to_owned(),
        json!({}).to_string(),
        json!({"yinz_version":"test","cached_data":[]}).to_string(),
        json!({"yinz_version":"test","cached_data":{"quicknav":-1}}).to_string(),
        json!({"yinz_version":"test","cached_data":{"quicknav":1.5}}).to_string(),
        json!({"yinz_version":"test","cached_data":{"quicknav":9007199254740992_u64}}).to_string(),
    ] {
        let (mut runtime, host) = tips(Some(cache));
        assert_eq!(
            runtime.invoke("bar-cached-tip", vec![]).unwrap(),
            "quicknav"
        );
        assert!(written(&host).is_none());
    }
    let (mut runtime, host) = tips(None);
    host.lock()
        .unwrap()
        .failures
        .insert("FsMetadata".into(), "permission denied".into());
    assert_eq!(
        runtime.invoke("bar-cached-tip", vec![]).unwrap(),
        "quicknav"
    );
    assert!(written(&host).is_none());
}

#[test]
fn every_tip_uses_a_fitting_form_and_short_viewports_render_nothing() {
    let (mut runtime, _) = tips(None);
    let mode = serde_json::to_value(ModeInfo::default()).unwrap();
    for name in NAMES {
        let full = runtime
            .invoke("bar-tip", vec![mode.clone(), json!(name), json!(1000)])
            .unwrap();
        assert!(!full["part"].as_str().unwrap().is_empty(), "{name}");
        let length = full["len"].as_u64().unwrap();
        for width in [0, 20, 60, length.saturating_sub(1), length] {
            let line = runtime
                .invoke("bar-tip", vec![mode.clone(), json!(name), json!(width)])
                .unwrap();
            assert!(
                line["len"].as_u64().unwrap() <= width,
                "{name} width {width}"
            );
            if width == 0 {
                assert_eq!(line["part"], "");
            }
        }
    }
}

#[test]
fn rust_tip_forms_match_steel() {
    use yinz_builtins::bar_tips::render_tip;
    use yinz_types::{
        data::{InputMode, PaletteColor},
        geometry::{Direction, Resize},
        input::actions::Action,
        keys::{BareKey, KeyWithModifier},
    };

    let (mut runtime, _) = tips(None);
    let key = KeyWithModifier::new;
    let custom = ModeInfo {
        keybinds: vec![
            (
                InputMode::Normal,
                vec![
                    (
                        key(BareKey::Char('界')).with_ctrl_modifier(),
                        vec![Action::NewPane {
                            direction: None,
                            pane_name: None,
                            start_suppressed: false,
                        }],
                    ),
                    (
                        key(BareKey::Char('h')),
                        vec![Action::MoveFocus {
                            direction: Direction::Left,
                        }],
                    ),
                    (
                        key(BareKey::Char('←')),
                        vec![Action::MoveFocus {
                            direction: Direction::Left,
                        }],
                    ),
                    (
                        key(BareKey::Right),
                        vec![Action::MoveFocus {
                            direction: Direction::Right,
                        }],
                    ),
                    (
                        key(BareKey::Char('+')).with_alt_modifier(),
                        vec![Action::Resize {
                            resize: Resize::Increase,
                            direction: None,
                        }],
                    ),
                    (
                        key(BareKey::Char('=')).with_alt_modifier(),
                        vec![Action::Resize {
                            resize: Resize::Increase,
                            direction: None,
                        }],
                    ),
                    (
                        key(BareKey::Char('p'))
                            .with_ctrl_modifier()
                            .with_alt_modifier(),
                        vec![Action::SwitchToMode {
                            input_mode: InputMode::Pane,
                        }],
                    ),
                ],
            ),
            (
                InputMode::Pane,
                vec![
                    (
                        key(BareKey::Char('←')),
                        vec![Action::MoveFocusOrTab {
                            direction: Direction::Left,
                        }],
                    ),
                    (
                        key(BareKey::Char('l')),
                        vec![Action::MoveFocusOrTab {
                            direction: Direction::Right,
                        }],
                    ),
                    (
                        key(BareKey::Char('λ')),
                        vec![
                            Action::ToggleFloatingPanes,
                            Action::SwitchToMode {
                                input_mode: InputMode::Normal,
                            },
                        ],
                    ),
                    (
                        key(BareKey::Char('f')),
                        vec![
                            Action::TogglePaneFrames,
                            Action::SwitchToMode {
                                input_mode: InputMode::Normal,
                            },
                        ],
                    ),
                ],
            ),
            (
                InputMode::Tab,
                vec![(
                    key(BareKey::Char('s')),
                    vec![
                        Action::ToggleActiveSyncTab,
                        Action::SwitchToMode {
                            input_mode: InputMode::Normal,
                        },
                    ],
                )],
            ),
        ],
        ..Default::default()
    };
    let mut custom = custom;
    custom.style.colors.text_unselected.base = PaletteColor::EightBit(14);
    custom.style.colors.text_unselected.emphasis_2 = PaletteColor::Rgb((1, 2, 3));
    for mode in [ModeInfo::default(), custom] {
        let wire = json!(&mode);
        for name in NAMES.into_iter().chain(["unknown"]) {
            let compare = |runtime: &mut Runtime, width| {
                let result = runtime
                    .invoke("bar-tip", vec![wire.clone(), json!(name), json!(width)])
                    .unwrap();
                let (part, len) = render_tip(&mode, name, width);
                assert_eq!(
                    json!({"part":part,"len":len}),
                    result,
                    "{name}, width {width}"
                );
                len
            };
            compare(&mut runtime, 0);
            let mut width = 1000;
            for _ in 0..3 {
                let len = compare(&mut runtime, width);
                assert!(len > 0, "{name}, width {width}");
                assert_eq!(compare(&mut runtime, len), len);
                width = len - 1;
            }
            assert_eq!(compare(&mut runtime, width), 0);
        }
    }
}

#[test]
fn rust_tip_cache_matches_steel_bridge_fallback() {
    let counts = |extra, quicknav| {
        let mut counts: serde_json::Map<_, _> = (0..extra)
            .map(|i| (format!("extra{i:05}"), json!(1)))
            .collect();
        counts.insert("quicknav".into(), json!(quicknav));
        counts
    };
    let exact = json!({"yinz_version":"test","cached_data":counts(49_996, 20)});
    let over = json!({"yinz_version":"test","cached_data":counts(50_001, 21)});
    let deep = format!(
        r#"{{"yinz_version":"test","cached_data":{{"quicknav":20}},"ignored":{}0{}}}"#,
        "[".repeat(64),
        "]".repeat(64)
    );
    let expected = json!({"yinz_version":"test","cached_data":counts(49_996, 21)});
    let actor = Actor {
        id: 1,
        generation: None,
    };

    for (source, updated, expected_candidates) in [
        (exact.to_string(), Some(expected), None),
        (over.to_string(), None, Some(50_002)),
        (deep, None, None),
    ] {
        compare_tip_cache_load(&actor, source, updated, expected_candidates);
    }
}

#[test]
fn rust_tip_cache_matches_client_id_write_limit() {
    check_scoped_write_limit(None, 4_194_284);
}

#[test]
fn rust_tip_cache_matches_attachment_write_limit() {
    check_scoped_write_limit(Some("12345678-1234-1234-1234-123456789abc"), 4_194_281);
}

fn check_scoped_write_limit(generation: Option<&str>, limit: usize) {
    let actor = Actor {
        id: 1,
        generation: generation.map(str::to_owned),
    };
    let overhead = r#"{"yinz_version":"test","cached_data":{"":1,"quicknav":21}}"#.len();
    for len in [limit, limit + 1] {
        let name = "x".repeat(len - overhead);
        let source =
            json!({"yinz_version":"test","cached_data":{(&name):1,"quicknav":20}}).to_string();
        assert_eq!(source.len(), len);
        let updated = (len == limit)
            .then(|| json!({"yinz_version":"test","cached_data":{(&name):1,"quicknav":21}}));
        compare_tip_cache_load(&actor, source, updated, None);
    }
}

fn compare_tip_cache_load(
    actor: &Actor,
    source: String,
    updated: Option<Value>,
    expected_candidates: Option<usize>,
) {
    use yinz_builtins::bar_tips::cached_tip;
    use yinz_plugin_sdk::{
        testing::{parent, Harness},
        types::data::FileMetadata,
        Host as SdkHost, Plugin, PluginCommand, TypedReply,
    };

    #[derive(Default)]
    struct Tip {
        expected_candidates: Option<usize>,
        selected: String,
    }
    impl Plugin for Tip {
        fn load(&mut self, _: BTreeMap<String, String>, host: &mut SdkHost<'_>) {
            self.selected = cached_tip(host, |len| {
                assert_eq!(self.expected_candidates.take(), Some(len));
                // The lexical first name is an extra entry, so rejection must change the result.
                0
            });
        }
    }

    let path = "/tmp/status-bar-tips.cache";
    assert!(source.len() < 8 * 1024 * 1024);
    let (mut runtime, host) = tips(Some(source.clone()));
    runtime
        .eval(
            r#"
        (define selected-tip #f)
        (define (load configuration) (set! selected-tip (bar-cached-tip)))
    "#,
        )
        .unwrap();
    runtime
        .invoke("yinz-async-enter", vec![actor.clone().into_sdk()])
        .unwrap();
    runtime.load(json!({})).unwrap();
    let selected = runtime.value("selected-tip").unwrap();
    assert_eq!(selected, "quicknav");
    assert_eq!(written(&host), updated);
    let metadata = PluginCommand::FsMetadata {
        path: path.into(),
        follow_symlinks: false,
    };
    let read = PluginCommand::FsRead {
        path: path.into(),
        max_bytes: None,
        offset: None,
    };
    let commands = &host.lock().unwrap().commands;
    assert_eq!(commands.len(), if updated.is_some() { 4 } else { 3 });
    for (command, expected) in
        commands
            .iter()
            .zip([&metadata, &read, &PluginCommand::GetYinzVersion])
    {
        assert_eq!(
            &yinz_steel::binary::decode_command(command.clone()).unwrap(),
            expected
        );
    }

    let mut harness = Harness::start(
        Tip {
            expected_candidates,
            ..Default::default()
        },
        parent(),
    )
    .unwrap();
    let file = FileMetadata {
        is_file: true,
        len: source.len() as u64,
        ..Default::default()
    };
    harness
        .expect(metadata, TypedReply::FsMetadata(Some(file)))
        .unwrap();
    harness
        .expect(read, TypedReply::FsRead(source.into_bytes()))
        .unwrap();
    harness
        .expect(
            PluginCommand::GetYinzVersion,
            TypedReply::String("test".into()),
        )
        .unwrap();
    if let Some(updated) = updated {
        let expected = PluginCommand::FsWrite {
            path: path.into(),
            contents: serde_json::to_vec(&updated).unwrap(),
            append: false,
            create_dirs: false,
        };
        harness.expect(expected, TypedReply::Boolean(true)).unwrap();
    }
    harness.load(actor.clone(), BTreeMap::new(), false).unwrap();
    harness.verify().unwrap();
    assert!(harness.plugin().expected_candidates.is_none());
    assert_eq!(selected, harness.plugin().selected);
}
