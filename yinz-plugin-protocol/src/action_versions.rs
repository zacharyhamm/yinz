//! Which SDK first knew each action.
//!
//! An SDK decodes the actions in its events into its own `Action`. One that it does not know used
//! to make the whole event undecodable, and that ended the plugin.
use std::borrow::Cow;

use yinz_types::{
    data::{Event, KeybindsVec},
    input::actions::{Action, ActionKind},
};

/// The name that an SDK plugin gives for its runner. Its version is the SDK's.
pub const SDK_RUNNER: &str = "yinz-plugin-sdk";

/// The SDK revision that the documentation pins, and the version it reports.
pub const DOCUMENTED_SDK: (&str, &str) = ("7aa908c1fa5fc98b49c4f8ace2b27bfba0640511", "0.1.3");

/// Every action added since 0.1.2-alpha.40, with the first release that has it. A build between
/// two releases reports the earlier one, and gets `NoOp` although it may know the action.
const ADDED: [(ActionKind, &str); 4] = [
    (ActionKind::PanPane, "0.1.2"),
    (ActionKind::FollowPaneCursor, "0.1.2"),
    (ActionKind::OpenSessions, "0.1.3"),
    (ActionKind::RunMacro, "0.1.9"),
];

/// The SDK version that `action` needs, or `None` if every SDK knows it. An action that wraps a
/// newer one needs what that one needs.
pub fn action_added_in(action: &Action) -> Option<&'static str> {
    if let Action::SkipConfirm { action } = action {
        return action_added_in(action);
    }
    let kind = ActionKind::from(action);
    ADDED
        .iter()
        .find(|(added, _)| *added == kind)
        .map(|(_, version)| *version)
}

/// Action kinds hidden from this runner in events and guarded binding comparisons.
pub fn withheld_action_kinds(knows: impl Fn(&str) -> bool) -> Vec<ActionKind> {
    ADDED
        .iter()
        .filter(|(_, version)| !knows(version))
        .map(|(kind, _)| *kind)
        .collect()
}

pub fn action_is_withheld(action: &Action, withheld: &[ActionKind]) -> bool {
    match action {
        Action::SkipConfirm { action } => action_is_withheld(action, withheld),
        _ => withheld.contains(&ActionKind::from(action)),
    }
}

/// `event` with `NoOp` in place of each action hidden from this runner.
pub fn withhold_actions<'a>(event: &'a Event, withheld: &[ActionKind]) -> Cow<'a, Event> {
    if withheld.is_empty() {
        return Cow::Borrowed(event);
    }
    let unknown = |action: &Action| action_is_withheld(action, withheld);
    let any_unknown = |keybinds: &KeybindsVec| {
        let mut keys = keybinds.iter().flat_map(|(_, keys)| keys);
        keys.any(|(_, actions)| actions.iter().any(unknown))
    };
    let affected = match event {
        Event::UserAction(action, ..) | Event::ActionComplete(action, ..) => unknown(action),
        Event::InitialKeybinds(keybinds) => any_unknown(keybinds),
        Event::ModeUpdate(mode) => any_unknown(&mode.keybinds),
        _ => false,
    };
    if !affected {
        return Cow::Borrowed(event);
    }
    let mut event = event.clone();
    let withhold = |action: &mut Action| {
        if unknown(action) {
            *action = Action::NoOp;
        }
    };
    match &mut event {
        Event::UserAction(action, ..) | Event::ActionComplete(action, ..) => withhold(action),
        Event::InitialKeybinds(keybinds)
        | Event::ModeUpdate(yinz_types::data::ModeInfo { keybinds, .. }) => keybinds
            .iter_mut()
            .flat_map(|(_, keys)| keys)
            .flat_map(|(_, actions)| actions)
            .for_each(withhold),
        _ => {},
    }
    Cow::Owned(event)
}

#[cfg(test)]
#[path = "unit/action_versions.rs"]
mod tests;
