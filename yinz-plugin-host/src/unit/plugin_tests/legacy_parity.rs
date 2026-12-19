use super::runtime_parity::Pair;
use std::collections::BTreeMap;
use yinz_types::data::Event;

#[test]
fn actual_wasm_and_steel_configuration_leader_edits_and_unlock_capture() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "actual_wasm_and_steel_configuration_leader_edits_and_unlock_capture",
    );
    let mut pair = Pair::new("configuration", BTreeMap::new());
    pair.mode(false);
    pair.viewports();
    pair.key("Down");
    pair.key("Space");
    pair.key("Down");
    pair.key("Down");
    pair.key("Space");
    pair.viewports();
    pair.key("Enter");
    pair.viewports();
    pair.key("Esc");
    pair.mode(true);
    pair.viewports();
    pair.key("Down");
    pair.key("Space");
    pair.viewports();
    pair.key("Alt Esc");
    pair.key("Ctrl a");
    // A saved rebind now names the managed file it was written to. The configuration UI tests
    // pin that message; with the recorded wording, every frame keeps parity.
    pair.with_legacy_text(
        "screen-notification",
        "Configuration applied and saved to disk.",
        "Applied and saved to config.d/yinz-managed.kdl.",
        Pair::viewports,
    );
}

#[test]
fn actual_wasm_and_steel_configuration_presets_and_setup_wizard() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "actual_wasm_and_steel_configuration_presets_and_setup_wizard",
    );
    let mut pair = Pair::new("configuration", BTreeMap::new());
    pair.mode(false);
    pair.key("Tab");
    pair.viewports();
    pair.key("Down");
    pair.key("Enter");
    pair.viewports();
    pair.key("Esc");
    pair.key("Down");
    pair.key("Down");
    pair.key("Ctrl a");
    // The three-step onboarding now intentionally differs from the recorded one-step
    // wizard. Its transitions, picker, and project persistence are covered by the
    // builtin configuration UI tests; normal preset editing retains parity here.
}

#[test]
fn actual_wasm_and_steel_configuration_notifications_and_custom_bindings() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "actual_wasm_and_steel_configuration_notifications_and_custom_bindings",
    );
    let mut pair = Pair::new("configuration", BTreeMap::new());
    pair.mode(false);
    let mut custom = pair.mode.clone();
    custom.keybinds.iter_mut().for_each(|(_, bindings)| {
        bindings.iter_mut().for_each(|(key, _)| {
            if !key.key_modifiers.is_empty() {
                key.key_modifiers = "Super Shift g"
                    .parse::<yinz_types::data::KeyWithModifier>()
                    .unwrap()
                    .key_modifiers;
            }
        })
    });
    pair.event(Event::ModeUpdate(custom.clone()));
    pair.viewports();
    custom.keybinds.clear();
    pair.event(Event::ModeUpdate(custom));
    pair.viewports();
    pair.event(Event::FailedToWriteConfigToDisk {
        file_path: Some("/tmp/config.kdl".into()),
        reason: Some("read only".into()),
    });
    pair.viewports();
    pair.key("Down");
    pair.viewports();
    pair.key("Enter");
    pair.commands();
}
