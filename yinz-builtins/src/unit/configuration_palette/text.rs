use super::super::text::{self, Named, ACTIONS, HOOKS, MODES, PLUGINS_BUILT_IN, RETIRED, SECTIONS};
use super::*;
use std::collections::BTreeSet;
use yinz_plugin_sdk::types::{
    configuration::{timing, CATEGORIES},
    data::InputMode,
    input::hooks::HookPoint,
};

/// The parser's names. This crate cannot link the parser.
fn parser_names(list: &str) -> BTreeSet<&'static str> {
    let source = include_str!("../../../../yinz-config/src/editor.rs");
    let (_, rest) = source.split_once(&format!("const {list}: ")).unwrap();
    let (_, rest) = rest.split_once("= &[").unwrap();
    let (names, _) = rest.split_once("];").unwrap();
    names.split('"').skip(1).step_by(2).collect()
}

fn names(table: &[Named]) -> BTreeSet<&'static str> {
    let names: BTreeSet<_> = table.iter().map(|entry| entry.name).collect();
    assert_eq!(names.len(), table.len(), "a name is listed twice");
    names
}

#[test]
fn every_section_mode_hook_and_action_has_its_text() {
    let sections: BTreeSet<_> = SECTIONS.iter().map(|section| section.name).collect();
    assert_eq!(sections, parser_names("SECTIONS"));
    assert_eq!(names(&ACTIONS), parser_names("ACTION_NAMES"));
    let hooks: BTreeSet<_> = HookPoint::ALL.iter().map(|hook| hook.as_str()).collect();
    assert_eq!(names(&HOOKS), hooks);
    for mode in names(&MODES) {
        assert!(mode.parse::<InputMode>().is_ok(), "{mode}");
    }
    let plugins: BTreeSet<_> = crate::BUILTINS.iter().map(|plugin| plugin.tag).collect();
    assert_eq!(names(&PLUGINS_BUILT_IN), plugins);
    let modes = parser_modes();
    assert_eq!(names(&MODES).len(), modes, "a mode has no text");
    for name in RETIRED {
        assert!(text::action(name).unwrap().label.ends_with("(unused)"));
    }
    let categories = CATEGORIES.map(|(name, _)| name);
    for section in &SECTIONS {
        assert!(categories.contains(&section.category), "{}", section.name);
    }
}

fn parser_modes() -> usize {
    let source = include_str!("../../../../yinz-plugin-types/src/data.rs");
    let (_, rest) = source.split_once("pub enum InputMode {").unwrap();
    let (body, _) = rest.split_once("\n}").unwrap();
    let variants = body.lines().map(str::trim);
    variants
        .filter(|line| line.ends_with(',') && !line.starts_with(['/', '#']))
        .count()
}

#[test]
fn texts_are_short_plain_and_not_repeated() {
    let sections = SECTIONS.iter().map(|section| (section.label, section.help));
    let named = [&MODES[..], &HOOKS[..], &ACTIONS[..], &PLUGINS_BUILT_IN[..]];
    let named = named.into_iter().flatten();
    let all: Vec<_> = sections
        .chain(named.map(|named| (named.label, named.help)))
        .collect();
    let mut seen = BTreeSet::new();
    for (label, help) in all {
        let words = label.split(' ').count();
        assert!((1..=4).contains(&words), "{label}");
        assert!(label.starts_with(|c: char| c.is_uppercase()), "{label}");
        assert!(!label.contains(['_', '…']), "{label}");
        assert!(help.chars().count() <= 100, "{help}");
        assert!(help.ends_with('.') && !help.contains("  "), "{help}");
        assert!(!help.contains('_'), "{help}");
        assert_ne!(help.trim_end_matches('.'), label);
        assert!(seen.insert(help), "{help}");
    }
    let labels: BTreeSet<_> = ACTIONS.iter().map(|action| action.label).collect();
    assert_eq!(labels.len(), ACTIONS.len(), "two actions share a label");
}

#[test]
fn action_labels_name_the_value_that_matters() {
    let label =
        |name: &str, arguments: Vec<Value>| text::action_label(&node(name, arguments, vec![]));
    assert_eq!(label("NewPane", vec![]), "New pane");
    assert_eq!(
        label("NewPane", vec![json!("stacked")]),
        "New pane: stacked on this pane"
    );
    assert_eq!(label("MoveFocus", vec![json!("left")]), "Move focus: left");
    assert_eq!(
        label("Resize", vec![json!("increase Left")]),
        "Resize pane: larger to the left"
    );
    assert_eq!(label("GoToTab", vec![json!(3)]), "Go to tab: 3");
    assert_eq!(
        label("SwitchToMode", vec![json!("renametab")]),
        "Switch mode: Rename tab"
    );
    assert_eq!(label("TabNameInput", vec![json!(0)]), "Type tab name");
    assert_eq!(label("WriteChars", vec![json!(" ")]), "Send text");
    assert_eq!(label("SomeNewAction", vec![]), "Some new action");
}

#[test]
fn timings_say_when_a_change_counts() {
    assert_eq!(text::applies(timing::SESSION), None);
    assert_eq!(
        text::applies(timing::NEXT_SESSION).unwrap(),
        "Applies when the next session starts"
    );
    assert_eq!(text::applies("Later").unwrap(), "Later");
}
