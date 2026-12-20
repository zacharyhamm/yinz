//! Checks of the Scheme modules the bars share.
use std::collections::BTreeMap;

use serde_json::json;
use yinz_steel::Runtime;
use yinz_types::data::ModeInfo;

/// Loads `source` as an entrypoint beside the shared modules.
fn modules(source: &str) -> Runtime {
    crate::tests::plugin_with_source("compact-bar", source, json!({}), BTreeMap::new(), "").0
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
