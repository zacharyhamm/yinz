//! Which keys Yinz takes from a window that runs an app with a pane in the session.
//!
//! The window gives its app every other key itself, so that the session never gets them. The
//! server works out the keys with the same lookup as for a key that it gets, and says which input
//! of the window they already account for.
use crate::{
    app_pane::AppPaneId,
    keys::{BareKey, KeyModifier, KeyWithModifier},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// What a window asks for with a number of its own. The server does it after all that the window
/// sent before, and then reports the number in [`AppKeys::handled`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppKeysRequest {
    /// Only report the number.
    Settle,
    /// The user typed the `g` that follows `Ctrl+g` in Locked mode. If that is in time, the server
    /// reports the number in [`AppKeys::quoted`] too, and the app gets a `Ctrl+g`.
    Quote,
    /// The user typed something that only the window knows. It ends a `Ctrl+g` that waits for its
    /// `g`, and closes an open context menu.
    Interrupt,
}

/// What happens to a key that a [`KeySet`] does not name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum OtherKeys {
    /// It is for the pane that has the focus.
    #[default]
    Pane,
    /// Yinz takes it. A letter is only typed into a name or a search.
    Text,
    /// Yinz takes it.
    Yinz,
}

/// The keys that Yinz takes from one client in its current mode.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeySet {
    /// Yinz takes these, and each of them can change the mode or the focus.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub moving: BTreeSet<KeyWithModifier>,
    /// Yinz takes these too. They change neither.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub steady: BTreeSet<KeyWithModifier>,
    pub others: OtherKeys,
    /// Yinz takes typed text. It can have a key for itself and leave text to the pane.
    pub text: bool,
    /// A `Ctrl+g` waits for its `g`, and any key ends that.
    pub pair: bool,
}

/// What a context menu that is open does with keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MenuKeys {
    /// It waits for its rows, and `Esc` closes it.
    Waiting,
    /// It has rows to choose from.
    Ready,
}

impl MenuKeys {
    /// Whether the menu uses this key. Any other key closes it and does what it always does.
    pub fn takes(self, key: &KeyWithModifier) -> bool {
        match key.bare_key {
            BareKey::Esc => true,
            BareKey::Down
            | BareKey::Up
            | BareKey::Char('j')
            | BareKey::Char('k')
            | BareKey::Enter => self == Self::Ready && key.key_modifiers.is_empty(),
            _ => false,
        }
    }
}

/// What a key that the user typed is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyUse {
    /// The pane that has the focus.
    Pane,
    /// Yinz, where it can change the mode or the focus.
    Moving,
    /// Yinz, where it changes neither.
    Steady,
}

/// What one client has to know to give its app the keys that Yinz does not take.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppKeys {
    /// The number of the last [`AppKeysRequest`] that is done. All of this report accounts for what
    /// the window sent before it.
    pub handled: u64,
    /// The number of the last [`AppKeysRequest::Quote`] that was in time. 0 if none was.
    #[serde(default)]
    pub quoted: u64,
    /// The focus has just come to an app, and the keys may not account for that yet. Another
    /// report follows at once.
    #[serde(default)]
    pub unsettled: bool,
    /// The keys are those of the last report.
    #[serde(default)]
    pub same_keys: bool,
    /// None if no app of this client has a pane in the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<KeySet>,
    /// The app whose pane has the focus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<AppPaneId>,
    /// A plugin has the focus. It can move the focus after any key.
    #[serde(default)]
    pub plugin: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu: Option<MenuKeys>,
    /// A pane gets the focus when the pointer comes to it.
    #[serde(default)]
    pub hover: bool,
}

impl AppKeys {
    const LIMIT: usize = 64 * 1024;

    /// None if the report is too large.
    pub(super) fn encode(&self) -> Option<Vec<u8>> {
        let bytes = serde_json::to_vec(self).ok()?;
        (bytes.len() <= Self::LIMIT).then_some(bytes)
    }

    pub(super) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > Self::LIMIT {
            return None;
        }
        let report: Self = serde_json::from_slice(bytes).ok()?;
        (report.quoted <= report.handled && !(report.same_keys && report.keys.is_some()))
            .then_some(report)
    }

    /// Take the keys of the last report, if this one does not repeat them.
    pub fn follow(&mut self, last: Option<Self>) {
        if std::mem::take(&mut self.same_keys) {
            self.keys = last.and_then(|last| last.keys);
        }
    }

    /// What this key is for, unless a `Ctrl+g` waits for its `g`.
    pub fn use_of(&self, key: &KeyWithModifier) -> KeyUse {
        let Some(keys) = &self.keys else {
            return KeyUse::Pane;
        };
        if keys.moving.contains(key) || self.menu.is_some_and(|menu| menu.takes(key)) {
            return KeyUse::Moving;
        }
        let steady =
            keys.steady.contains(key) || (keys.others == OtherKeys::Text && is_letter(key));
        match (steady, keys.others) {
            // It also closes the menu, which then takes no more keys.
            (true, _) if self.menu.is_some() => KeyUse::Moving,
            (true, _) => KeyUse::Steady,
            (false, OtherKeys::Pane) => KeyUse::Pane,
            (false, OtherKeys::Text | OtherKeys::Yinz) => KeyUse::Moving,
        }
    }
}

/// Whether the key types a character and nothing else.
fn is_letter(key: &KeyWithModifier) -> bool {
    matches!(key.bare_key, BareKey::Char(_))
        && key
            .key_modifiers
            .iter()
            .all(|modifier| *modifier == KeyModifier::Shift)
}

#[cfg(test)]
#[path = "../unit/app_keys_tests.rs"]
mod tests;
