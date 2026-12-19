//! Checks of the Scheme modules the bars share.
use std::collections::BTreeMap;

use serde_json::json;
use yinz_steel::Runtime;
use yinz_types::data::ModeInfo;

/// Loads `source` as an entrypoint beside the shared modules.
fn modules(source: &str) -> Runtime {
    crate::tests::plugin_with_source("status-bar", source, json!({}), BTreeMap::new(), "").0
}

#[test]
fn shared_bar_defaults_key_normalization_and_selection_match_wire_types() {
    let mut runtime = modules(r#"(require "./bar/default-mode.scm" "./bar/keys.scm")"#);
    assert_eq!(
        runtime.invoke("bar-default-mode", vec![]).unwrap(),
        serde_json::to_value(ModeInfo::default()).unwrap()
    );
    let capital = json!({"bare_key":{"Char":"A"},"key_modifiers":[]});
    let shifted = json!({"bare_key":{"Char":"a"},"key_modifiers":["Shift"]});
    assert_eq!(
        runtime
            .invoke("bar-equal?", vec![capital, shifted])
            .unwrap(),
        json!(true)
    );
    assert_eq!(
        runtime
            .invoke(
                "bar-key-label",
                vec![json!({"bare_key":"Left","key_modifiers":["Shift","Ctrl"]})]
            )
            .unwrap(),
        json!("Ctrl Shift ←")
    );
    assert_eq!(
        runtime
            .invoke("bar-key-separator", vec![json!(["←", "→"])])
            .unwrap(),
        json!("")
    );
    assert_eq!(
        runtime
            .invoke("bar-key-separator", vec![json!(["a", "b"])])
            .unwrap(),
        json!("|")
    );
    let keys = json!([
        {"bare_key":{"Char":"a"},"key_modifiers":["Alt"]},
        {"bare_key":"Right","key_modifiers":[]},
        {"bare_key":"Left","key_modifiers":[]}
    ]);
    assert_eq!(
        runtime.invoke("bar-own-key", vec![keys]).unwrap(),
        json!([{ "bare_key":"Left", "key_modifiers":[] }])
    );
    let binding = json!({"bare_key":{"Char":"a"},"key_modifiers":["Alt"]});
    let map = json!([
        [binding,[{"LaunchPlugin":{"plugin":{"Alias":{"name":"configuration"}}}}]],
        [binding,[{"KeybindPipe":{"name":"fixture_message"}}]]
    ]);
    assert_eq!(
        runtime
            .invoke("bar-plugin-keys", vec![map.clone(), json!("configuration")])
            .unwrap(),
        json!([binding])
    );
    assert_eq!(
        runtime
            .invoke("bar-pipe-keys", vec![map, json!("fixture_message")])
            .unwrap(),
        json!([binding])
    );
}

#[test]
fn disabled_groups_hide_group_shortcuts_but_keep_numbered_tabs() {
    let mut runtime = modules(r#"(require "./bar/keys.scm")"#);
    let key = json!({"bare_key":{"Char":"g"},"key_modifiers":[]});
    let bindings = json!([[key,["NewTabGroup"]], [key,["MovePaneToNextTabGroup"]], [key,[{"GoToTabInGroup":{"index":2}}]]]);
    let mut mode = json!({"mode":"Tab", "tab_groups":false, "keybinds":[["Tab",bindings]]});
    let filtered = runtime
        .invoke("bar-mode-keymap", vec![mode.clone()])
        .unwrap();
    assert_eq!(filtered.as_array().unwrap(), &vec![bindings[2].clone()]);
    mode["tab_groups"] = json!(null);
    assert_eq!(
        runtime.invoke("bar-mode-keymap", vec![mode]).unwrap(),
        bindings
    );
}

#[test]
fn rust_status_hints_match_steel() {
    use yinz_builtins::bar_hints::{hints_for_mode, render_hints};
    use yinz_types::{
        data::InputMode::*,
        input::{
            actions::Action,
            layout::{PluginAlias, RunPluginOrAlias},
        },
        keys::KeyWithModifier,
    };

    let mut runtime = modules(
        r#"
        (require "./bar/hints.scm" "./bar/style.scm" "./bar/keys.scm")
        (define (fixture-render mi width groups padding)
          (bar-render-hints mi width groups (lambda (first label keys)
            (if (null? keys) (bar-line "" 0)
              (let ((part (string-append (if first "[" "/" ) label ":"
                          (string-join (map bar-key-label keys) ",") "]")))
                (bar-line part (+ (string-length part) padding)))))))
        "#,
    );

    let config = yinz_config::config::Config::from_kdl(
        include_str!("../../../yinz-config/assets/config/default.kdl"),
        None,
    )
    .unwrap();
    let mut modes = [
        Normal,
        Locked,
        Resize,
        Pane,
        Tab,
        Scroll,
        EnterSearch,
        Search,
        RenameTab,
        RenamePane,
        Session,
        Move,
        Prompt,
        Tmux,
        Agent,
        Select,
        Notifications,
    ]
    .into_iter()
    .map(|mode| ModeInfo {
        mode,
        keybinds: config.keybinds.to_keybinds_vec(),
        ..Default::default()
    })
    .collect::<Vec<_>>();
    let binding = |key: &str, actions| (key.parse::<KeyWithModifier>().unwrap(), actions);
    let switch = |input_mode| Action::SwitchToMode { input_mode };
    // These duplicate sequences make the original-map exceptions observable.
    for (mode, bindings) in [
        (
            Move,
            vec![
                binding("z", vec![switch(Locked)]),
                binding("a", vec![switch(Locked)]),
            ],
        ),
        (
            Notifications,
            vec![
                binding("a", vec![switch(Locked)]),
                binding("Esc", vec![switch(Locked)]),
            ],
        ),
        (
            Select,
            vec![
                binding("Ctrl b", vec![Action::Copy]),
                binding("c", vec![Action::Copy]),
            ],
        ),
        (
            Tab,
            vec![
                binding("Left", vec![Action::GoToPreviousTab, Action::NewTabGroup]),
                binding("h", vec![Action::GoToPreviousTab]),
                binding("Right", vec![Action::GoToNextTab]),
                binding("p", vec![Action::GoToPreviousTabGroup]),
                binding("m", vec![Action::MovePaneToNextTabGroup]),
            ],
        ),
    ] {
        for tab_groups in [None, Some(false)] {
            modes.push(ModeInfo {
                mode,
                base_mode: Some(Locked),
                tab_groups,
                keybinds: vec![(mode, bindings.clone())],
                ..Default::default()
            });
        }
    }
    modes.push(ModeInfo {
        mode: Pane,
        ..Default::default()
    });

    let configure = |cwd: &str| Action::LaunchOrFocusPlugin {
        plugin: RunPluginOrAlias::Alias(PluginAlias {
            name: "configuration".into(),
            initial_cwd: Some(cwd.into()),
            ..Default::default()
        }),
        should_float: false,
        move_to_focused_tab: false,
        should_open_in_place: false,
        close_replaced_pane: false,
        skip_cache: false,
        tab_id: None,
    };
    for (different_cwd, write, wrapped, expected) in [
        (true, false, false, "c"),
        (false, false, false, "Ctrl b"),
        (false, true, false, "Ctrl b"),
        (false, true, true, "Ctrl b"),
    ] {
        let actions = |key: &str, cwd| {
            let mut actions = Vec::new();
            if write {
                let action = Action::Write {
                    key_with_modifier: Some(key.parse().unwrap()),
                    bytes: vec![65],
                    is_kitty_keyboard_protocol: false,
                };
                actions.push(if wrapped {
                    Action::SkipConfirm {
                        action: Box::new(action),
                    }
                } else {
                    action
                });
            }
            actions.push(configure(cwd));
            actions
        };
        let mode = ModeInfo {
            mode: Session,
            keybinds: vec![(
                Session,
                vec![
                    binding(
                        "c",
                        actions("Shift a", if different_cwd { "/second" } else { "/first" }),
                    ),
                    binding("Ctrl b", actions("A", "/first")),
                ],
            )],
            ..Default::default()
        };
        let hints = runtime
            .invoke("bar-hints-for-mode", vec![json!(mode), json!(true)])
            .unwrap();
        assert_eq!(
            hints[3],
            json!([
                "Configure",
                "Config",
                [expected.parse::<KeyWithModifier>().unwrap()]
            ])
        );
        modes.push(mode);
    }

    for mi in modes {
        let wire = json!(&mi);
        for (groups, padding) in [(true, 0), (false, 3)] {
            let hints = hints_for_mode(&mi, groups);
            let steel = runtime
                .invoke("bar-hints-for-mode", vec![wire.clone(), json!(groups)])
                .unwrap();
            assert_eq!(json!(hints), steel, "{:?}", mi.mode);

            let render = |first, label: &str, keys: &[KeyWithModifier]| {
                let prefix = if first { "[" } else { "/" };
                let keys = keys
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                let part = format!("{prefix}{label}:{keys}]");
                let width = part.chars().count() + padding;
                (part, width)
            };
            let total = |short| {
                hints
                    .iter()
                    .filter(|hint| !hint.2.is_empty())
                    .map(|(long, brief, keys)| {
                        render(false, if short { brief } else { long }, keys).1
                    })
                    .sum::<usize>()
            };
            let long = total(false);
            let short = total(true);
            for width in [
                0,
                4,
                5,
                17,
                short.saturating_sub(1),
                short,
                long.saturating_sub(1),
                long,
            ] {
                let (part, len) = render_hints(&mi, width, groups, render);
                let steel = runtime
                    .invoke(
                        "fixture-render",
                        vec![wire.clone(), json!(width), json!(groups), json!(padding)],
                    )
                    .unwrap();
                assert_eq!(
                    json!({"part":part,"len":len}),
                    steel,
                    "{:?}, groups {groups}, width {width}",
                    mi.mode
                );
            }
        }
    }
}
