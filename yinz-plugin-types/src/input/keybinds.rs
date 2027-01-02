use std::collections::{BTreeMap, HashMap};

use super::actions::Action;
use crate::data::{InputMode, InputMode::Locked, KeybindsVec};
use crate::internal_ids::SessionName;
use crate::keys::{BareKey, KeyWithModifier};

use serde::{Deserialize, Serialize};
use std::fmt;

/// A reachable Locked mode needs an exit this keyboard can send without leaving the session.
pub fn can_leave_locked<'a>(
    bindings: impl IntoIterator<Item = (InputMode, &'a KeyWithModifier, &'a [Action])>,
    live: InputMode,
    kitty_keyboard: bool,
    session_name: Option<&SessionName>,
) -> bool {
    let mut reachable = live == Locked;
    for (mode, key, actions) in bindings {
        if mode != Locked {
            reachable |= requests_locked(actions);
        } else if (kitty_keyboard || key.legacy_terminal_can_send())
            && has_attached_exit(actions, session_name)
        {
            return true;
        }
    }
    !reachable
}

fn requested_mode(action: &Action) -> Option<InputMode> {
    match action {
        Action::SwitchToMode { input_mode } | Action::SwitchModeForAllClients { input_mode } => {
            Some(*input_mode)
        },
        _ => None,
    }
}

pub fn requests_locked(actions: &[Action]) -> bool {
    actions
        .iter()
        .any(|action| requested_mode(action) == Some(Locked))
}

fn has_attached_exit(actions: &[Action], session_name: Option<&SessionName>) -> bool {
    let mut mode = Locked;
    let mut may_hold_palette_input = false;
    for action in actions {
        match action {
            Action::ToggleCommandPalette
            | Action::OpenAgents
            | Action::OpenSessions
            | Action::RunMacro { .. } => {
                // Dismissal can restore the mode in effect when the palette opened.
                if mode == Locked {
                    return false;
                }
                may_hold_palette_input = true;
            },
            Action::Detach => return false,
            Action::SwitchSession { name, .. } if Some(name) != session_name => return false,
            Action::SkipConfirm { action } if **action == Action::Quit => return false,
            _ => {
                if let Some(requested) = requested_mode(action) {
                    // A later Locked request can take effect if the palette did not open.
                    if may_hold_palette_input && requested == Locked {
                        return false;
                    }
                    mode = requested;
                }
            },
        }
    }
    mode != Locked
}

/// Used in the config struct
#[derive(Clone, PartialEq, Deserialize, Serialize, Default)]
pub struct Keybinds(pub HashMap<InputMode, HashMap<KeyWithModifier, Vec<Action>>>);

impl fmt::Debug for Keybinds {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        // Keep debug output ordered by the original spelling. Lookup treats
        // uppercase and explicit Shift as the same binding.
        struct AsWritten<'a>(&'a HashMap<KeyWithModifier, Vec<Action>>);

        impl fmt::Debug for AsWritten<'_> {
            fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
                let mut entries: Vec<_> = self.0.iter().collect();
                entries.sort_unstable_by_key(|(key, _)| (key.bare_key, &key.key_modifiers));
                f.debug_map().entries(entries).finish()
            }
        }

        let modes: BTreeMap<_, _> = self
            .0
            .iter()
            .map(|(mode, bindings)| (mode, AsWritten(bindings)))
            .collect();
        write!(f, "{modes:#?}")
    }
}

// On a keybinding hit, avoid allocating a fallback action on the input path.
#[deny(clippy::or_fun_call)]
impl Keybinds {
    pub fn get_actions_for_key_in_mode(
        &self,
        mode: &InputMode,
        key: &KeyWithModifier,
    ) -> Option<&Vec<Action>> {
        self.0
            .get(mode)
            .and_then(|normal_mode_keybindings| normal_mode_keybindings.get(key))
    }
    pub fn get_actions_for_key_in_mode_or_default_action(
        &self,
        mode: &InputMode,
        key_with_modifier: &KeyWithModifier,
        raw_bytes: Vec<u8>,
        default_input_mode: InputMode,
        key_is_kitty_protocol: bool,
    ) -> Vec<Action> {
        self.0
            .get(mode)
            .and_then(|mode_keybindings| {
                if raw_bytes == [10] {
                    handle_ctrl_j(mode_keybindings, &raw_bytes, key_is_kitty_protocol)
                } else {
                    mode_keybindings.get(key_with_modifier).cloned()
                }
            })
            .unwrap_or_else(|| {
                vec![self.default_action_for_mode(
                    mode,
                    Some(key_with_modifier),
                    raw_bytes,
                    default_input_mode,
                    key_is_kitty_protocol,
                )]
            })
    }
    pub fn get_input_mode_mut(
        &mut self,
        input_mode: &InputMode,
    ) -> &mut HashMap<KeyWithModifier, Vec<Action>> {
        self.0.entry(*input_mode).or_default()
    }
    pub fn default_action_for_mode(
        &self,
        mode: &InputMode,
        key_with_modifier: Option<&KeyWithModifier>,
        raw_bytes: Vec<u8>,
        default_input_mode: InputMode,
        key_is_kitty_protocol: bool,
    ) -> Action {
        match *mode {
            mode if mode == InputMode::Locked || mode == default_input_mode => Action::Write {
                key_with_modifier: key_with_modifier.cloned(),
                bytes: raw_bytes,
                is_kitty_keyboard_protocol: key_is_kitty_protocol,
            },
            InputMode::RenameTab => Action::TabNameInput { input: raw_bytes },
            InputMode::RenamePane => Action::PaneNameInput { input: raw_bytes },
            InputMode::EnterSearch => Action::SearchInput { input: raw_bytes },
            _ => Action::NoOp,
        }
    }
    pub fn to_keybinds_vec(&self) -> KeybindsVec {
        let mut ret = vec![];
        for (mode, mode_binds) in &self.0 {
            let mut mode_binds_vec: Vec<(KeyWithModifier, Vec<Action>)> = vec![];
            for (key, actions) in mode_binds {
                mode_binds_vec.push((key.clone(), actions.clone()));
            }
            ret.push((*mode, mode_binds_vec))
        }
        ret
    }
    pub fn merge(&mut self, mut other: Keybinds) {
        for (other_input_mode, mut other_input_mode_keybinds) in other.0.drain() {
            let input_mode_keybinds = self.0.entry(other_input_mode).or_default();
            for (other_action, other_action_keybinds) in other_input_mode_keybinds.drain() {
                input_mode_keybinds.insert(other_action, other_action_keybinds);
            }
        }
    }
}

const MAX_SHORTCUT_SEARCH_DEPTH: usize = 4;

pub fn shortcut_for_action(
    keybinds: &KeybindsVec,
    base_mode: InputMode,
    is_target_action: impl Fn(&Action) -> bool,
) -> Option<Vec<KeyWithModifier>> {
    let mode_binds = |mode: InputMode| -> Vec<&(KeyWithModifier, Vec<Action>)> {
        let mut binds: Vec<_> = keybinds
            .iter()
            .find(|(bind_mode, _)| *bind_mode == mode)
            .map(|(_, binds)| binds.iter().collect())
            .unwrap_or_default();
        binds.sort_by(|(a, _), (b, _)| a.cmp(b));
        binds
    };
    let mut visited: Vec<InputMode> = vec![base_mode];
    let mut queue: Vec<(InputMode, Vec<KeyWithModifier>)> = vec![(base_mode, vec![])];
    for _ in 0..MAX_SHORTCUT_SEARCH_DEPTH {
        let mut next_queue: Vec<(InputMode, Vec<KeyWithModifier>)> = vec![];
        for (mode, path) in &queue {
            let binds = mode_binds(*mode);
            for (key, actions) in &binds {
                if actions.iter().any(&is_target_action) {
                    let mut shortcut = path.clone();
                    shortcut.push(key.clone());
                    return Some(shortcut);
                }
            }
            for (key, actions) in binds {
                for action in actions {
                    if let Action::SwitchToMode {
                        input_mode: next_mode,
                    } = action
                        && !visited.contains(next_mode)
                    {
                        visited.push(*next_mode);
                        let mut next_path = path.clone();
                        next_path.push(key.clone());
                        next_queue.push((*next_mode, next_path));
                    }
                }
            }
        }
        if next_queue.is_empty() {
            return None;
        }
        queue = next_queue;
    }
    None
}

// we need to do this because [10] in standard STDIN, [10] is both Enter (without a carriage
// return) and ctrl-j - so here, if ctrl-j is bound we return its bound action, and otherwise we
// just write the raw bytes to the terminal and let whichever program is there decide what they are
fn handle_ctrl_j(
    mode_keybindings: &HashMap<KeyWithModifier, Vec<Action>>,
    raw_bytes: &[u8],
    key_is_kitty_protocol: bool,
) -> Option<Vec<Action>> {
    let ctrl_j = KeyWithModifier::new(BareKey::Char('j')).with_ctrl_modifier();
    if mode_keybindings.get(&ctrl_j).is_some() {
        mode_keybindings.get(&ctrl_j).cloned()
    } else {
        Some(vec![Action::Write {
            key_with_modifier: Some(ctrl_j),
            bytes: raw_bytes.to_vec().clone(),
            is_kitty_keyboard_protocol: key_is_kitty_protocol,
        }])
    }
}

#[cfg(test)]
#[path = "unit/keybinds.rs"]
mod tests;
