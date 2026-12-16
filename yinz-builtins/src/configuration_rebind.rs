//! Draft and per-binding edits for the Configuration leader editor.

use crate::{
    common_ui::effective_default_mode,
    configuration_presets::{
        default_lock_except, DEFAULT_SECONDARY_EXCEPT, NOTIFICATION_ACTIVATE_EXCEPT,
        NOTIFICATION_ACTIVATE_KEY, NOTIFICATION_GUARD_AMONG, NOTIFICATION_RETURN_EXCEPT,
        NOTIFICATION_RETURN_KEY, UNLOCK_ENTRY_EXCEPT, UNLOCK_SECONDARY_AMONG, UNLOCK_SELECT_CANCEL,
    },
};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};
use yinz_plugin_sdk::types::{
    data::{BareKey, InputMode, InputMode::*, KeyModifier, KeyWithModifier, ModeInfo},
    geometry::{Direction, Resize},
    input::actions::Action,
};

const MODES: [InputMode; 17] = [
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
];

type Modifiers = BTreeSet<KeyModifier>;
type Slot = (InputMode, KeyWithModifier);
type Bindings = BTreeMap<Slot, Vec<Action>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModifierField {
    Primary,
    Secondary,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Intent {
    Apply,
    Save,
    Reset,
    Close,
    Captured,
    CaptureCancelled,
    ReservedExit,
}

/// The actual mutation target for one canonical mode/key pair.
#[derive(Clone, Copy, Debug)]
pub enum WriteTarget<'a> {
    Unknown,
    Layered,
    /// Current runtime actions, or confirmed absence. The caller also confirms
    /// that editor overrides and plugin defaults cannot mask or refill this slot.
    Unlayered(Option<&'a [Action]>),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct BindingEdits {
    pub keys_to_unbind: Vec<(InputMode, KeyWithModifier)>,
    pub keys_to_rebind: Vec<(InputMode, KeyWithModifier, Vec<Action>)>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Conflict {
    SnapshotUnavailable,
    Binding {
        mode: InputMode,
        key: KeyWithModifier,
        reason: BindingConflict,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum BindingConflict {
    WriteTargetUnavailable,
    Layered,
    UnderlayMismatch {
        effective: Option<Vec<Action>>,
        underlay: Option<Vec<Action>>,
    },
    Occupied {
        existing: Vec<Action>,
        proposed: Action,
    },
    /// Choose a free chord to avoid adopting an independent binding.
    AlreadyBound,
    CompetingDestinations {
        first: Action,
        second: Action,
    },
    ProtectedExit,
    AmbiguousToggle,
    /// Choose an ordinary chord or restore this old toggle slot before using
    /// modified Escape or Enter, which requires a recognizable full toggle.
    ModifiedExitNeedsCompleteToggle,
    /// Restore the Locked exit before editing the surviving primary shortcuts.
    MissingPrimaryAnchor,
    /// Restore the matching Locked exit before recapturing the toggle.
    MissingToggleAnchor,
    /// Restore the base-mode New Pane binding before editing the surviving secondary shortcuts.
    MissingSecondaryAnchor,
    LastLockedExit,
}

#[derive(Default)]
pub struct RebindDraft {
    snapshot: Option<Snapshot>,
    primary: Option<Modifiers>,
    secondary: Option<Modifiers>,
    unlock: Option<KeyWithModifier>,
    capturing: bool,
}

struct Snapshot {
    base: InputMode,
    live: InputMode,
    bindings: Bindings,
    toggle: Option<KeyWithModifier>,
    secondary: Option<KeyWithModifier>,
    independent_slots: BTreeSet<Slot>,
    primary_keys: [char; PRIMARY_MODES.len()],
}

impl RebindDraft {
    /// Refresh the full effective keymap, retaining pending choices for the same base mode.
    pub fn refresh(&mut self, info: &ModeInfo) {
        let mut snapshot = Snapshot::new(info);
        if self.snapshot.as_ref().map_or(Normal, |old| old.base) != snapshot.base {
            self.reset();
        }
        let previous = self
            .snapshot
            .as_ref()
            .filter(|previous| previous.base == snapshot.base);
        if let Some(previous) = previous {
            snapshot.retain_independent_slots(previous);
        }
        snapshot.toggle = snapshot.infer_toggle();
        snapshot.secondary = snapshot.infer_secondary();
        let previous_shape = previous.filter(|previous| previous.toggle == snapshot.toggle);
        snapshot.infer_primary_keys(previous_shape);
        if let Some(previous) = previous {
            if let Some(modifiers) = &self.primary {
                let mut moves = previous.changes();
                if !modifiers.is_empty()
                    && previous
                        .plan_primary(modifiers, self.secondary(), &mut moves)
                        .is_ok()
                    && snapshot.observed_move(&moves)
                {
                    snapshot.toggle = chord(
                        previous
                            .toggle
                            .as_ref()
                            .map_or(BareKey::Char('g'), |key| key.bare_key),
                        Some(modifiers),
                    );
                    snapshot.primary_keys = previous.primary_keys;
                }
            }
            if let Some(key) = &self.unlock {
                let mut moves = previous.changes();
                if previous.plan_toggle(key, &mut moves).is_ok() && snapshot.observed_move(&moves) {
                    snapshot.toggle = Some(key.clone());
                }
            }
            snapshot.refresh_secondary(previous, self.secondary.as_ref());
        }
        self.snapshot = Some(snapshot);
        self.clear_matching_choices();
    }

    pub fn primary(&self) -> Option<&BTreeSet<KeyModifier>> {
        self.primary
            .as_ref()
            .or_else(|| self.inferred_modifiers(ModifierField::Primary))
    }

    pub fn secondary(&self) -> Option<&BTreeSet<KeyModifier>> {
        self.secondary
            .as_ref()
            .or_else(|| self.inferred_modifiers(ModifierField::Secondary))
    }

    pub fn unlock(&self) -> Option<&KeyWithModifier> {
        if self.unlock_first() {
            self.unlock
                .as_ref()
                .or_else(|| self.snapshot.as_ref()?.toggle.as_ref())
        } else {
            None
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.primary.is_some() || self.secondary.is_some() || self.unlock.is_some()
    }

    pub fn reset(&mut self) {
        self.primary = None;
        self.secondary = None;
        self.unlock = None;
        self.capturing = false;
    }

    pub fn toggle_modifier(&mut self, field: ModifierField, modifier: KeyModifier) {
        if self.capturing || (field == ModifierField::Primary && self.unlock_first()) {
            return;
        }
        let mut modifiers = match field {
            ModifierField::Primary => self.primary(),
            ModifierField::Secondary => self.secondary(),
        }
        .cloned()
        .unwrap_or_default();
        if !modifiers.remove(&modifier) {
            modifiers.insert(modifier);
        }
        match field {
            ModifierField::Primary => self.primary = Some(modifiers),
            ModifierField::Secondary => self.secondary = Some(modifiers),
        }
        self.clear_matching_choices();
    }

    pub fn begin_capture(&mut self) {
        self.capturing = self.unlock_first();
    }

    pub fn is_capturing(&self) -> bool {
        self.capturing
    }

    /// Produce an intent for the caller. Reset intents can be enacted with [Self::reset].
    pub fn key(&mut self, key: KeyWithModifier) -> Option<Intent> {
        let key = canonical(key);
        if self.capturing {
            if plain_exit(&key) {
                return Some(if key.bare_key == BareKey::Esc {
                    self.capturing = false;
                    Intent::CaptureCancelled
                } else {
                    Intent::ReservedExit
                });
            }
            self.capturing = false;
            self.unlock = Some(key);
            self.clear_matching_choices();
            return Some(Intent::Captured);
        }

        let ctrl_only =
            key.key_modifiers.len() == 1 && key.key_modifiers.contains(&KeyModifier::Ctrl);
        match key.bare_key {
            BareKey::Char('a') if ctrl_only => Some(Intent::Save),
            BareKey::Char('c') if ctrl_only => Some(Intent::Reset),
            BareKey::Enter if key.key_modifiers.is_empty() => Some(Intent::Apply),
            BareKey::Esc if key.key_modifiers.is_empty() => Some(Intent::Close),
            _ => None,
        }
    }

    /// Compute an all-or-nothing delta from the latest effective snapshot.
    ///
    /// At dispatch, the owning server must revalidate the effective bindings,
    /// writable slots, client, live mode and base mode in the same serialized
    /// operation as the mutation. Queuing a bare RebindKeys cannot provide
    /// those guarantees. The caller also owns persistence, including wider
    /// save targets, earlier unsaved edits and deliberate saves of empty deltas.
    pub fn plan<'a>(
        &self,
        lookup: impl FnMut(InputMode, &KeyWithModifier) -> WriteTarget<'a>,
    ) -> Result<BindingEdits, Conflict> {
        if !self.is_dirty() {
            return Ok(BindingEdits::default());
        }
        let snapshot = self
            .snapshot
            .as_ref()
            .ok_or(Conflict::SnapshotUnavailable)?;
        let mut changes = snapshot.changes();
        if let Some(primary) = &self.primary {
            snapshot.plan_primary(primary, self.secondary(), &mut changes)?;
        }
        if let Some(unlock) = &self.unlock {
            snapshot.plan_toggle(unlock, &mut changes)?;
        }
        if let Some(secondary) = &self.secondary {
            snapshot.plan_secondary(secondary, &mut changes)?;
        }
        let edits = changes.validate(lookup)?;
        if let Some(old) = &snapshot.toggle
            && self.primary.as_ref().is_some_and(Modifiers::is_empty)
            && changes.removals.contains(&(Locked, old.clone()))
        {
            changes.check_locked_exit(snapshot.live, old)?;
        }
        Ok(edits)
    }

    fn unlock_first(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.base == Locked)
    }

    fn inferred_modifiers(&self, field: ModifierField) -> Option<&Modifiers> {
        let snapshot = self.snapshot.as_ref()?;
        let key = match field {
            ModifierField::Primary if snapshot.base == Locked => None,
            ModifierField::Primary => snapshot.toggle.as_ref(),
            ModifierField::Secondary => snapshot.secondary.as_ref(),
        };
        key.map(|key| &key.key_modifiers)
    }

    fn clear_matching_choices(&mut self) {
        let matches = |pending: &Modifiers, inferred: Option<&Modifiers>| {
            inferred.map_or_else(|| pending.is_empty(), |inferred| pending == inferred)
        };
        if self.primary.as_ref().is_some_and(|pending| {
            matches(pending, self.inferred_modifiers(ModifierField::Primary))
        }) {
            self.primary = None;
        }
        if self.secondary.as_ref().is_some_and(|pending| {
            matches(pending, self.inferred_modifiers(ModifierField::Secondary))
        }) {
            self.secondary = None;
        }
        if self.unlock.as_ref().is_some_and(|pending| {
            self.snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.toggle.as_ref())
                == Some(pending)
        }) {
            self.unlock = None;
        }
    }
}

impl Snapshot {
    fn new(info: &ModeInfo) -> Self {
        let base = effective_default_mode(info);
        let bindings: Bindings = info
            .keybinds
            .iter()
            .flat_map(|(mode, bindings)| {
                bindings
                    .iter()
                    .map(move |(key, actions)| ((*mode, canonical(key.clone())), actions.clone()))
            })
            .collect();
        Self {
            base,
            live: info.mode,
            bindings,
            toggle: None,
            secondary: None,
            independent_slots: BTreeSet::new(),
            primary_keys: PRIMARY_MODES.map(|(_, ordinary, _)| ordinary),
        }
    }

    fn changes(&self) -> Changes<'_> {
        Changes::new(&self.bindings, &self.independent_slots)
    }

    fn infer_primary_keys(&mut self, previous: Option<&Self>) {
        let modifiers = self.toggle.as_ref().map(|key| &key.key_modifiers);
        for (index, (target, ordinary, alternate)) in PRIMARY_MODES.into_iter().enumerate() {
            self.primary_keys[index] = alternate
                .filter(|alternate| {
                    let matches = |bare| {
                        letter(bare, modifiers).map_or(0, |key| {
                            MODES
                                .into_iter()
                                .filter(|mode| *mode != Locked)
                                .filter(|mode| {
                                    self.matches_owned(*mode, &key, &primary_action(target, *mode))
                                })
                                .count()
                        })
                    };
                    let alternate_matches = matches(*alternate);
                    let known =
                        previous.is_some_and(|previous| previous.primary_keys[index] == *alternate);
                    alternate_matches > matches(ordinary) && (known || alternate_matches >= 2)
                })
                .unwrap_or(ordinary);
        }
    }

    fn matches_owned(&self, mode: InputMode, key: &KeyWithModifier, action: &Action) -> bool {
        !self.independent_slots.contains(&(mode, key.clone()))
            && matches_binding(&self.bindings, mode, key, action)
    }

    fn infer_toggle(&self) -> Option<KeyWithModifier> {
        self.bindings
            .keys()
            .filter(|(mode, key)| {
                *mode == Locked
                    && !plain_exit(key)
                    && self.matches_owned(Locked, key, &switch(Normal))
            })
            .map(|(_, key)| {
                let entries = MODES
                    .into_iter()
                    .filter(|mode| *mode != Locked)
                    .filter(|mode| {
                        self.base != Locked
                            || (toggle_mode(*mode) && !unlock_select_cancel(*mode, key))
                    })
                    .filter(|mode| self.matches_owned(*mode, key, &switch(Locked)))
                    .count();
                let primary_shortcuts = if self.base != Locked && entries == 0 {
                    self.bindings
                        .iter()
                        .filter(|((mode, shortcut), actions)| {
                            shortcut.key_modifiers == key.key_modifiers
                                && primary_shortcut(*mode, shortcut, actions)
                                && !self.independent_slots.contains(&(*mode, shortcut.clone()))
                        })
                        .count()
                } else {
                    0
                };
                (key, entries, primary_shortcuts)
            })
            .filter(|(_, entries, shortcuts)| *entries > 0 || *shortcuts > 1)
            .min_by_key(|(key, entries, shortcuts)| {
                (
                    Reverse(*entries),
                    Reverse(*shortcuts),
                    key.bare_key != BareKey::Char('g'),
                )
            })
            .map(|(key, _, _)| key.clone())
    }

    fn retain_independent_slots(&mut self, previous: &Self) {
        self.independent_slots.extend(
            previous
                .independent_slots
                .iter()
                .filter(|slot| self.bindings.get(*slot) == previous.bindings.get(*slot))
                .cloned(),
        );
    }

    fn observed_move(&mut self, changes: &Changes<'_>) -> bool {
        let unchanged = |slot: &Slot| self.bindings.get(slot) == changes.bindings.get(slot);
        let applied = (!changes.removals.is_empty() || !changes.destinations.is_empty())
            && changes.removals.iter().all(|slot| !unchanged(slot))
            && changes.destinations.iter().all(|(slot, action)| {
                (!changes.bindings.contains_key(slot) || changes.removals.contains(slot))
                    && matches_binding(&self.bindings, slot.0, &slot.1, action)
            });
        if applied {
            // Identical bindings outside the moved slots are still independent.
            self.independent_slots.extend(
                changes
                    .skipped
                    .iter()
                    .filter(|slot| unchanged(slot))
                    .cloned(),
            );
        }
        applied
    }

    fn infer_secondary(&self) -> Option<KeyWithModifier> {
        let mut matches_by_modifier = BTreeMap::new();
        for (_, key) in self.secondary_evidence() {
            *matches_by_modifier.entry(&key.key_modifiers).or_insert(0) += 1;
        }
        self.secondary_anchors()
            .map(|(_, key)| {
                let matches = matches_by_modifier
                    .get(&key.key_modifiers)
                    .copied()
                    .unwrap_or_default();
                (key, matches)
            })
            // A lone New Pane shortcut may be independent of the Default leader.
            .filter(|(_, matches)| self.base == Locked || *matches > 0)
            .min_by_key(|(key, matches)| (Reverse(*matches), key.bare_key != BareKey::Char('n')))
            .map(|(key, _)| key.clone())
    }

    fn refresh_secondary(&mut self, previous: &Self, staged: Option<&Modifiers>) {
        if let Some(modifiers) = staged {
            let mut moves = previous.changes();
            if previous.plan_secondary(modifiers, &mut moves).is_ok() && self.observed_move(&moves)
            {
                self.secondary = letter(
                    'n',
                    (self.base == Locked || !modifiers.is_empty()).then_some(modifiers),
                );
                if self.secondary.is_none() {
                    self.independent_slots.extend(
                        previous
                            .secondary_anchors()
                            .chain(previous.secondary_shortcuts())
                            .filter(|slot| self.bindings.get(*slot) == previous.bindings.get(*slot))
                            .cloned(),
                    );
                    self.secondary = self.infer_secondary();
                }
                return;
            }
        }
        if self.secondary.is_none()
            && let Some(old) = &previous.secondary
        {
            let mut moves = previous.changes();
            if previous
                .plan_secondary(&old.key_modifiers, &mut moves)
                .is_ok()
                && moves
                    .removals
                    .iter()
                    .any(|slot| self.bindings.get(slot) == previous.bindings.get(slot))
            {
                self.secondary = previous.secondary.clone();
            }
        }
    }

    fn plan_primary(
        &self,
        modifiers: &Modifiers,
        secondary: Option<&Modifiers>,
        changes: &mut Changes,
    ) -> Result<(), Conflict> {
        let old = self.toggle.as_ref();
        if old.is_none()
            && let Some((slot, _)) = self.bindings.iter().find(|((mode, key), actions)| {
                (*mode != Locked
                    && !key.key_modifiers.is_empty()
                    && key.bare_key == BareKey::Char('g')
                    && actions.as_slice() == [switch(Locked)])
                    || primary_shortcut(*mode, key, actions)
            })
        {
            return Err(binding_conflict(
                slot.clone(),
                BindingConflict::MissingPrimaryAnchor,
            ));
        }
        let old_modifiers = old.map(|key| &key.key_modifiers);
        let new = (!modifiers.is_empty()).then_some(modifiers);
        let toggle_key = old.map_or(BareKey::Char('g'), |key| key.bare_key);
        let lock_except = default_lock_except(secondary.is_some_and(|mods| !mods.is_empty()));
        for mode in MODES {
            if mode == Locked || !lock_except.contains(&mode) || (mode == Select && old.is_some()) {
                changes.move_binding(
                    mode,
                    chord(toggle_key, old_modifiers),
                    chord(toggle_key, new),
                    switch(if mode == Locked { Normal } else { Locked }),
                )?;
                if mode != Locked {
                    changes.move_binding(
                        mode,
                        letter('q', old_modifiers),
                        letter('q', new),
                        Action::Quit,
                    )?;
                }
            }
        }
        for ((target, _, _), key) in PRIMARY_MODES.into_iter().zip(self.primary_keys) {
            for mode in MODES.into_iter().filter(|mode| *mode != Locked) {
                changes.move_binding(
                    mode,
                    letter(key, old_modifiers),
                    letter(key, new),
                    primary_action(target, mode),
                )?;
            }
        }
        Ok(())
    }

    fn plan_toggle(&self, key: &KeyWithModifier, changes: &mut Changes) -> Result<(), Conflict> {
        if self.toggle.is_none()
            && let Some((slot, _)) = self.bindings.iter().find(|((mode, key), actions)| {
                *mode != Locked
                    && toggle_mode(*mode)
                    && !plain_exit(key)
                    && !unlock_select_cancel(*mode, key)
                    && actions.as_slice() == [switch(Locked)]
            })
        {
            return Err(binding_conflict(
                slot.clone(),
                BindingConflict::MissingToggleAnchor,
            ));
        }
        if let Some(previous) = &self.toggle
            && (exit_key(previous) || exit_key(key))
            && let Some(mode) = MODES
                .into_iter()
                .filter(|mode| toggle_mode(*mode))
                .find(|mode| !self.matches_owned(*mode, previous, &toggle_action(*mode)))
        {
            let (mode, reason) = if exit_key(previous) {
                (Locked, BindingConflict::AmbiguousToggle)
            } else {
                (mode, BindingConflict::ModifiedExitNeedsCompleteToggle)
            };
            return Err(binding_conflict((mode, previous.clone()), reason));
        }
        for mode in MODES.into_iter().filter(|mode| toggle_mode(*mode)) {
            changes.move_binding(
                mode,
                self.toggle.clone(),
                Some(key.clone()),
                toggle_action(mode),
            )?;
        }
        Ok(())
    }

    fn plan_secondary(&self, modifiers: &Modifiers, changes: &mut Changes) -> Result<(), Conflict> {
        let old = self.secondary.as_ref().map(|key| &key.key_modifiers);
        let has_new_modifiers = !modifiers.is_empty();
        let new = (self.base == Locked || has_new_modifiers).then_some(modifiers);
        if old.is_none()
            && let Some(slot) = self.secondary_evidence().next()
        {
            return Err(binding_conflict(
                slot.clone(),
                BindingConflict::MissingSecondaryAnchor,
            ));
        }
        for mode in MODES {
            if self.secondary_mode(mode) {
                for (bare, action) in ordinary_secondary() {
                    let old_key = if mode == self.base && action == NEW_PANE {
                        self.secondary.clone()
                    } else {
                        chord(bare, old)
                    };
                    changes.move_binding(mode, old_key, chord(bare, new), action)?;
                }
            }
            let old = old.filter(|modifiers| !modifiers.is_empty());
            let new = has_new_modifiers.then_some(modifiers);
            if !NOTIFICATION_ACTIVATE_EXCEPT.contains(&mode) {
                changes.move_binding(
                    mode,
                    letter(NOTIFICATION_ACTIVATE_KEY, old),
                    letter(NOTIFICATION_ACTIVATE_KEY, new),
                    Action::ActivateLastNotification,
                )?;
            }
            if let Some(action) = notification_return_action(mode) {
                changes.move_binding(
                    mode,
                    letter(NOTIFICATION_RETURN_KEY, old),
                    letter(NOTIFICATION_RETURN_KEY, new),
                    action,
                )?;
            }
        }
        Ok(())
    }

    fn secondary_anchors(&self) -> impl Iterator<Item = &Slot> {
        self.bindings.iter().filter_map(|(slot, actions)| {
            (slot.0 == self.base
                && actions.as_slice() == [NEW_PANE]
                && !self.independent_slots.contains(slot))
            .then_some(slot)
        })
    }

    fn secondary_evidence(&self) -> impl Iterator<Item = &Slot> {
        self.secondary_shortcuts().filter(|(mode, key)| {
            // The same independent New Pane chord can be configured in several modes.
            if matches_binding(&self.bindings, *mode, key, &NEW_PANE) {
                return false;
            }
            !NOTIFICATION_GUARD_AMONG.contains(mode)
                || key.bare_key != BareKey::Char(NOTIFICATION_RETURN_KEY)
                || NOTIFICATION_GUARD_AMONG
                    .iter()
                    .all(|mode| self.matches_owned(*mode, key, &Action::NoOp))
        })
    }

    fn secondary_shortcuts(&self) -> impl Iterator<Item = &Slot> {
        let ordinary = ordinary_secondary();
        self.bindings.iter().filter_map(move |(slot, actions)| {
            let (mode, key) = slot;
            let [action] = actions.as_slice() else {
                return None;
            };
            if (*mode == self.base && *action == NEW_PANE) || self.independent_slots.contains(slot)
            {
                return None;
            }
            let modified = !key.key_modifiers.is_empty();
            let ordinary_match = self.secondary_mode(*mode)
                && (modified || self.base == Locked)
                && ordinary
                    .iter()
                    .any(|(bare, expected)| *bare == key.bare_key && expected == action);
            let notification_match = modified
                && match key.bare_key {
                    BareKey::Char(NOTIFICATION_ACTIVATE_KEY) => {
                        !NOTIFICATION_ACTIVATE_EXCEPT.contains(mode)
                            && *action == Action::ActivateLastNotification
                    },
                    BareKey::Char(NOTIFICATION_RETURN_KEY) => {
                        notification_return_action(*mode).as_ref() == Some(action)
                    },
                    _ => false,
                };
            (ordinary_match || notification_match).then_some(slot)
        })
    }

    fn secondary_mode(&self, mode: InputMode) -> bool {
        if self.base == Locked {
            UNLOCK_SECONDARY_AMONG.contains(&mode)
        } else {
            !DEFAULT_SECONDARY_EXCEPT.contains(&mode)
        }
    }
}

struct Changes<'a> {
    bindings: &'a Bindings,
    independent: &'a BTreeSet<Slot>,
    skipped: BTreeSet<Slot>,
    removals: BTreeSet<Slot>,
    destinations: BTreeMap<Slot, Action>,
}

impl<'a> Changes<'a> {
    fn new(bindings: &'a Bindings, independent: &'a BTreeSet<Slot>) -> Self {
        Self {
            bindings,
            independent,
            skipped: BTreeSet::new(),
            removals: BTreeSet::new(),
            destinations: BTreeMap::new(),
        }
    }

    fn move_binding(
        &mut self,
        mode: InputMode,
        old: Option<KeyWithModifier>,
        new: Option<KeyWithModifier>,
        action: Action,
    ) -> Result<(), Conflict> {
        if let Some(old) = old {
            let slot = (mode, old);
            if self.independent.contains(&slot)
                || !matches_binding(self.bindings, mode, &slot.1, &action)
            {
                if let Some(new) = new
                    && matches_binding(self.bindings, mode, &new, &action)
                {
                    self.skipped.insert((mode, new));
                }
                return Ok(());
            }
            self.removals.insert(slot);
        }
        if let Some(new) = new {
            let slot = (mode, new);
            if let Some(first) = self.destinations.get(&slot) {
                if *first != action {
                    return Err(binding_conflict(
                        slot,
                        BindingConflict::CompetingDestinations {
                            first: first.clone(),
                            second: action,
                        },
                    ));
                }
            } else {
                self.destinations.insert(slot, action);
            }
        }
        Ok(())
    }

    fn validate<'target>(
        &self,
        mut lookup: impl FnMut(InputMode, &KeyWithModifier) -> WriteTarget<'target>,
    ) -> Result<BindingEdits, Conflict> {
        let mut edits = BindingEdits::default();
        for slot in self.removals.iter().chain(
            self.destinations
                .keys()
                .filter(|slot| !self.removals.contains(*slot)),
        ) {
            let (mode, key) = slot;
            let effective = self.bindings.get(slot).map(Vec::as_slice);
            let underlay = match lookup(*mode, key) {
                WriteTarget::Unlayered(actions) => actions,
                WriteTarget::Unknown => {
                    return Err(binding_conflict(
                        slot.clone(),
                        BindingConflict::WriteTargetUnavailable,
                    ))
                },
                WriteTarget::Layered => {
                    return Err(binding_conflict(slot.clone(), BindingConflict::Layered))
                },
            };
            if effective != underlay {
                return Err(binding_conflict(
                    slot.clone(),
                    BindingConflict::UnderlayMismatch {
                        effective: effective.map(<[Action]>::to_vec),
                        underlay: underlay.map(<[Action]>::to_vec),
                    },
                ));
            }
            let remove = self.removals.contains(slot);
            if let Some(action) = self.destinations.get(slot) {
                if let Some(actions) = effective {
                    if exit_key(key) {
                        return Err(binding_conflict(
                            slot.clone(),
                            BindingConflict::ProtectedExit,
                        ));
                    }
                    if actions == std::slice::from_ref(action) {
                        if !remove {
                            return Err(binding_conflict(
                                slot.clone(),
                                BindingConflict::AlreadyBound,
                            ));
                        }
                        continue;
                    }
                    if !remove {
                        return Err(binding_conflict(
                            slot.clone(),
                            BindingConflict::Occupied {
                                existing: actions.to_vec(),
                                proposed: action.clone(),
                            },
                        ));
                    }
                }
                edits
                    .keys_to_rebind
                    .push((*mode, key.clone(), vec![action.clone()]));
            }
            if remove {
                edits.keys_to_unbind.push(slot.clone());
            }
        }
        Ok(edits)
    }

    fn check_locked_exit(&self, live: InputMode, old: &KeyWithModifier) -> Result<(), Conflict> {
        let mut locked_reachable = live == Locked;
        let mut has_exit = false;
        let final_modes = self
            .bindings
            .iter()
            .filter(|(slot, _)| {
                !self.removals.contains(*slot) && !self.destinations.contains_key(*slot)
            })
            .map(|((mode, _), actions)| (*mode, resulting_mode(*mode, actions)))
            .chain(self.destinations.iter().map(|((mode, _), action)| {
                (*mode, resulting_mode(*mode, std::slice::from_ref(action)))
            }));
        for (mode, after) in final_modes {
            locked_reachable |= mode != Locked && after == Locked;
            has_exit |= mode == Locked && after != Locked;
        }
        if locked_reachable && !has_exit {
            return Err(binding_conflict(
                (Locked, old.clone()),
                BindingConflict::LastLockedExit,
            ));
        }
        Ok(())
    }
}

fn resulting_mode(mode: InputMode, actions: &[Action]) -> InputMode {
    actions
        .iter()
        .rev()
        .find_map(|action| match action {
            Action::SwitchToMode { input_mode }
            | Action::SwitchModeForAllClients { input_mode } => Some(*input_mode),
            _ => None,
        })
        .unwrap_or(mode)
}

fn binding_conflict((mode, key): Slot, reason: BindingConflict) -> Conflict {
    Conflict::Binding { mode, key, reason }
}

fn canonical(mut key: KeyWithModifier) -> KeyWithModifier {
    if let BareKey::Char(character) = key.bare_key
        && character.is_ascii_uppercase()
    {
        key.bare_key = BareKey::Char(character.to_ascii_lowercase());
        key.key_modifiers.insert(KeyModifier::Shift);
    }
    key
}

fn exit_key(key: &KeyWithModifier) -> bool {
    matches!(key.bare_key, BareKey::Esc | BareKey::Enter)
}

fn plain_exit(key: &KeyWithModifier) -> bool {
    exit_key(key) && key.key_modifiers.is_empty()
}

fn chord(bare_key: BareKey, modifiers: Option<&Modifiers>) -> Option<KeyWithModifier> {
    modifiers.map(|modifiers| KeyWithModifier {
        bare_key,
        key_modifiers: modifiers.clone(),
    })
}

fn letter(bare: char, modifiers: Option<&Modifiers>) -> Option<KeyWithModifier> {
    chord(BareKey::Char(bare), modifiers)
}

fn switch(input_mode: InputMode) -> Action {
    Action::SwitchToMode { input_mode }
}

fn primary_action(target: InputMode, mode: InputMode) -> Action {
    switch(if mode == target || (target == Scroll && mode == Search) {
        Normal
    } else {
        target
    })
}

const PRIMARY_MODES: [(InputMode, char, Option<char>); 7] = [
    (Pane, 'p', None),
    (Tab, 't', None),
    (Resize, 'n', Some('r')),
    (Move, 'h', Some('m')),
    (Scroll, 's', None),
    (Session, 'o', None),
    (Agent, 'e', None),
];

fn primary_shortcut(mode: InputMode, key: &KeyWithModifier, actions: &[Action]) -> bool {
    if mode == Locked || key.key_modifiers.is_empty() {
        return false;
    }
    (key.bare_key == BareKey::Char('q') && actions == [Action::Quit])
        || PRIMARY_MODES.iter().any(|(target, ordinary, alternate)| {
            (key.bare_key == BareKey::Char(*ordinary)
                || alternate.is_some_and(|bare| key.bare_key == BareKey::Char(bare)))
                && actions == [primary_action(*target, mode)]
        })
}

fn toggle_mode(mode: InputMode) -> bool {
    mode == Locked || !UNLOCK_ENTRY_EXCEPT.contains(&mode)
}

fn unlock_select_cancel(mode: InputMode, key: &KeyWithModifier) -> bool {
    let (modifier, bare) = UNLOCK_SELECT_CANCEL;
    mode == Select
        && key.bare_key == BareKey::Char(bare)
        && key.key_modifiers.len() == 1
        && key.key_modifiers.contains(&modifier)
}

fn toggle_action(mode: InputMode) -> Action {
    switch(if mode == Locked { Normal } else { Locked })
}

fn matches_binding(
    bindings: &Bindings,
    mode: InputMode,
    key: &KeyWithModifier,
    action: &Action,
) -> bool {
    bindings
        .get(&(mode, key.clone()))
        .is_some_and(|actions| actions.as_slice() == std::slice::from_ref(action))
}

fn notification_return_action(mode: InputMode) -> Option<Action> {
    if NOTIFICATION_GUARD_AMONG.contains(&mode) {
        Some(Action::NoOp)
    } else if !NOTIFICATION_RETURN_EXCEPT.contains(&mode) {
        Some(Action::ReturnFromNotification)
    } else {
        None
    }
}

const NEW_PANE: Action = Action::NewPane {
    direction: None,
    pane_name: None,
    start_suppressed: false,
};

fn ordinary_secondary() -> [(BareKey, Action); 17] {
    use BareKey::{Char, Down, Left, Right, Up};
    let move_tab = |direction| Action::MoveTab { direction };
    let focus_or_tab = |direction| Action::MoveFocusOrTab { direction };
    let focus = |direction| Action::MoveFocus { direction };
    let resize = |resize| Action::Resize {
        resize,
        direction: None,
    };
    [
        (Char('n'), NEW_PANE),
        (Char('f'), Action::ToggleFloatingPanes),
        (Char('i'), move_tab(Direction::Left)),
        (Char('o'), move_tab(Direction::Right)),
        (Char('h'), focus_or_tab(Direction::Left)),
        (Left, focus_or_tab(Direction::Left)),
        (Char('l'), focus_or_tab(Direction::Right)),
        (Right, focus_or_tab(Direction::Right)),
        (Char('j'), focus(Direction::Down)),
        (Down, focus(Direction::Down)),
        (Char('k'), focus(Direction::Up)),
        (Up, focus(Direction::Up)),
        (Char('+'), resize(Resize::Increase)),
        (Char('='), resize(Resize::Increase)),
        (Char('-'), resize(Resize::Decrease)),
        (Char('['), Action::PreviousSwapLayout),
        (Char(']'), Action::NextSwapLayout),
    ]
}

#[cfg(test)]
#[path = "unit/configuration_rebind.rs"]
mod tests;
