use super::*;
use std::collections::BTreeSet;
use strum::IntoEnumIterator;
use yinz_types::data::{InputMode, ModeInfo};

/// Without an entry, an event with the new action ends every plugin whose SDK is older.
#[test]
fn every_action_since_the_oldest_pinned_sdk_has_its_version() {
    let known: BTreeSet<String> = include_str!("actions_0_1_2_alpha_40.txt")
        .lines()
        .map(str::to_owned)
        .collect();
    let current: BTreeSet<String> = ActionKind::iter().map(|kind| format!("{kind:?}")).collect();
    let added: BTreeSet<String> = ADDED.iter().map(|(kind, _)| format!("{kind:?}")).collect();
    let new: BTreeSet<_> = current.difference(&known).cloned().collect();
    assert_eq!(
        new, added,
        "add each new action to ADDED with the next release"
    );
    let removed: Vec<_> = known.difference(&current).collect();
    assert_eq!(removed, Vec::<&String>::new());
}

fn confirmed(action: Action) -> Action {
    Action::SkipConfirm {
        action: Box::new(action),
    }
}

#[test]
fn only_actions_that_need_a_newer_version_are_withheld() {
    let known = Action::Copy;
    let new = confirmed(confirmed(Action::OpenSessions));
    assert_eq!(action_added_in(&known), None);
    assert_eq!(action_added_in(&confirmed(known.clone())), None);
    assert_eq!(action_added_in(&new), Some("0.1.3"));

    let key = |key: &str| key.parse().unwrap();
    let keybinds = |second: Action| {
        let actions = vec![known.clone(), second];
        vec![(InputMode::Normal, vec![(key("Ctrl a"), actions)])]
    };
    let events = |action: Action| {
        [
            Event::UserAction(action.clone(), 1.into(), None, None),
            Event::ActionComplete(action.clone(), None, Default::default()),
            Event::InitialKeybinds(keybinds(action.clone())),
            Event::ModeUpdate(ModeInfo {
                keybinds: keybinds(action),
                ..Default::default()
            }),
        ]
    };
    for (event, withheld) in events(new).into_iter().zip(events(Action::NoOp)) {
        assert_eq!(
            *withhold_actions(&event, &withheld_action_kinds(|_| false)),
            withheld
        );
        assert!(matches!(
            withhold_actions(&event, &withheld_action_kinds(|version| version == "0.1.3")),
            Cow::Borrowed(_)
        ));
    }
}
