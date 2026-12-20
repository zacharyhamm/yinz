//! Draft and per-binding edits for the Configuration leader editor.

use crate::{
    common_ui::effective_default_mode,
    configuration_ownership::{acknowledge, choices, recheck, reopen, Choice, Record, Witness},
    configuration_presets::{
        default_lock_except, Preset, DEFAULT_SECONDARY_EXCEPT, NOTIFICATION_ACTIVATE_EXCEPT,
        NOTIFICATION_ACTIVATE_KEY, NOTIFICATION_GUARD_AMONG, NOTIFICATION_RETURN_EXCEPT,
        NOTIFICATION_RETURN_KEY, UNLOCK_ENTRY_EXCEPT, UNLOCK_SECONDARY_AMONG,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};
use yinz_plugin_sdk::types::{
    data::{
        BareKey, ExpectedBindings, InputMode, InputMode::*, KeyModifier, KeyWithModifier, ModeInfo,
    },
    geometry::{Direction, Resize},
    input::actions::Action,
    internal_ids::SessionName,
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

/// Toggle keys that the editor suggests while it captures one. Every terminal can send them.
pub const SUGGESTED_UNLOCK_KEYS: [&str; 4] = ["Ctrl g", "Alt g", "Alt ESC", "Ctrl SPACE"];

pub type Modifiers = BTreeSet<KeyModifier>;
pub(crate) type Slot = (InputMode, KeyWithModifier);
pub(crate) type Bindings = BTreeMap<Slot, Vec<Action>>;
pub(crate) type ManagedSlots = BTreeSet<(InputMode, ManagedKey)>;
type Catalog = BTreeMap<(InputMode, ManagedKey), Action>;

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

/// A managed position within a family, independent of its current chord.
/// The leader represents the lock toggle or a selected New Pane shortcut.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub enum ManagedKey {
    Leader,
    /// A fixed preset shortcut, or the selected New Pane key if no preset
    /// shortcut uses this key in the mode.
    Shortcut(BareKey),
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum FamilyOwnership {
    #[default]
    Unknown,
    /// The caller has established that there is no managed family.
    /// Enabling it uses the ordinary preset layout.
    Absent,
    /// The slots are an allowlist. Omitted slots stay excluded across moves.
    Selected {
        leader: Option<KeyWithModifier>,
        slots: BTreeSet<(InputMode, ManagedKey)>,
    },
    /// A cleared family retains its leader key and slot allowlist for reactivation.
    Inactive {
        bare_key: BareKey,
        slots: BTreeSet<(InputMode, ManagedKey)>,
    },
    /// Refresh lost a selected Locked exit. The surviving slots require reselection.
    LostLockedExit {
        leader: KeyWithModifier,
        slots: BTreeSet<(InputMode, ManagedKey)>,
    },
}

impl FamilyOwnership {
    fn leader(&self) -> Option<&KeyWithModifier> {
        match self {
            Self::Selected { leader, .. } => leader.as_ref(),
            Self::LostLockedExit { leader, .. } => Some(leader),
            Self::Unknown | Self::Absent | Self::Inactive { .. } => None,
        }
    }

    fn bare_key(&self) -> Option<BareKey> {
        match self {
            Self::Inactive { bare_key, .. } => {
                Some(canonical(KeyWithModifier::new(*bare_key)).bare_key)
            },
            _ => self.leader().map(|key| key.bare_key),
        }
    }
}

/// Caller-established ownership for one configured base mode.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ManagedOwnership {
    pub base: InputMode,
    /// The primary modifier in Default or the captured toggle in Unlock First.
    pub primary: FamilyOwnership,
    pub secondary: FamilyOwnership,
}

impl ManagedOwnership {
    pub fn family(&self, field: ModifierField) -> &FamilyOwnership {
        match field {
            ModifierField::Primary => &self.primary,
            ModifierField::Secondary => &self.secondary,
        }
    }

    pub(crate) fn family_mut(&mut self, field: ModifierField) -> &mut FamilyOwnership {
        match field {
            ModifierField::Primary => &mut self.primary,
            ModifierField::Secondary => &mut self.secondary,
        }
    }

    /// Ownership of a freshly generated preset with the given modifiers.
    /// Use this at preset creation, where the origin of the bindings is known.
    pub fn from_preset(preset: Preset, primary: &Modifiers, secondary: &Modifiers) -> Self {
        let (base, primary_family) = match preset {
            Preset::Default => (Normal, Family::Primary),
            Preset::UnlockFirst => (Locked, Family::Unlock),
        };
        let has_secondary = !secondary.is_empty();
        let equal = has_secondary && primary == secondary;
        let select = |family: Family, bare, modifiers: &Modifiers| FamilyOwnership::Selected {
            leader: Some(KeyWithModifier::new_with_modifiers(
                BareKey::Char(bare),
                modifiers.clone(),
            )),
            slots: family.preset_slots(has_secondary, equal),
        };
        let primary = if base == Normal && primary.is_empty() {
            FamilyOwnership::Absent
        } else {
            select(primary_family, 'g', primary)
        };
        let secondary = if base == Normal && !has_secondary {
            FamilyOwnership::Absent
        } else {
            select(Family::Secondary(base), 'n', secondary)
        };
        Self {
            base,
            primary,
            secondary,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct RebindPlan {
    pub edits: BindingEdits,
    /// Use after the caller confirms Apply. Carry this through refresh and reopening.
    /// A draft without a snapshot has no ownership to return.
    pub ownership: Option<ManagedOwnership>,
    /// The unrelated bindings left after the edits. It comes from the snapshot the edits were
    /// planned from, so a leader that another client adds meanwhile is not in it.
    pub witness: Witness,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Conflict {
    SnapshotUnavailable,
    /// Select the managed slots, or establish that the family is absent.
    OwnershipRequired(ModifierField),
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
    /// Choose an ordinary chord or select all toggle slots before using
    /// modified Escape or Enter.
    ModifiedExitNeedsCompleteToggle,
    /// Reselect the primary shortcuts after losing the selected Locked exit.
    MissingPrimaryAnchor,
    /// Reselect the toggle after losing the selected Locked exit.
    MissingToggleAnchor,
    /// The preset does not manage New Pane shortcuts in this mode.
    UnsupportedNewPaneMode,
    LastLockedExit,
}

#[derive(Default)]
pub struct RebindDraft {
    snapshot: Option<Snapshot>,
    primary: Option<ModifierChoice>,
    secondary: Option<ModifierChoice>,
    unlock: Option<KeyWithModifier>,
    capturing: bool,
    /// The bindings an applied plan replaced, until an update shows others. Updates queued
    /// before the plan still carry them.
    replaced: Option<Bindings>,
}

struct ModifierChoice {
    modifiers: Modifiers,
    // Keep the comparison value if a refresh loses ownership while this edit is pending.
    baseline: Modifiers,
}

struct Snapshot {
    live: InputMode,
    base_mode: Option<InputMode>,
    session_name: Option<SessionName>,
    kitty_keyboard: Option<bool>,
    bindings: Bindings,
    ownership: ManagedOwnership,
    witness: Witness,
    /// Other leaders that were live when the user selected this ownership. They are never
    /// stored, so the question comes back when the editor opens again.
    acknowledged: Witness,
    /// These bindings were already compared with the remembered records and the presets.
    recognized: bool,
}

impl RebindDraft {
    /// Refresh the effective keymap. Pass explicit ownership when opening with
    /// a known selection or replacing it.
    /// With no replacement, retain only verified slots from the same base.
    /// A slot lost on refresh stays excluded until the caller selects it again.
    /// A second live leader ends the ownership, unless the selection already acknowledged it.
    pub fn refresh(&mut self, info: &ModeInfo, ownership: Option<ManagedOwnership>) {
        let base = effective_default_mode(info);
        let bindings = bindings_of(info);
        if ownership.is_none()
            && self.replaced.as_ref() == Some(&bindings)
            && let Some(snapshot) = &mut self.snapshot
            && snapshot.ownership.base == base
        {
            snapshot.observe(info);
            return;
        }
        self.replaced = None;
        let previous = self.snapshot.take();
        if previous.as_ref().map_or(Normal, |old| old.ownership.base) != base {
            self.reset();
        }
        let mut snapshot = Snapshot::new(info, bindings);
        if let Some(ownership) = ownership {
            if ownership.base == base {
                snapshot.ownership = ownership;
                snapshot.retain_owned();
                for field in FIELDS {
                    snapshot.acknowledge(field);
                }
            }
        } else if let Some(previous) = previous.filter(|old| old.ownership.base == base) {
            snapshot.recognized = previous.recognized && previous.bindings == snapshot.bindings;
            snapshot.ownership = previous.ownership;
            snapshot.witness = previous.witness;
            snapshot.acknowledged = previous.acknowledged;
            snapshot.retain_owned();
            for field in FIELDS {
                recheck(
                    Family::new(field, base),
                    &snapshot.bindings,
                    snapshot.ownership.family_mut(field),
                    snapshot.witness.family_mut(field),
                    snapshot.acknowledged.family_mut(field),
                );
            }
        }
        self.snapshot = Some(snapshot);
        self.clear_matching_choices();
    }

    /// Whether [`Self::recognize`] has bindings it has not judged yet.
    pub fn needs_recognition(&self) -> bool {
        self.snapshot.as_ref().is_some_and(|snapshot| {
            !snapshot.recognized
                && FIELDS
                    .iter()
                    .any(|field| *snapshot.ownership.family(*field) == FamilyOwnership::Unknown)
        })
    }

    /// Resolve families of unknown ownership from remembered records, tried in order, or from
    /// the layouts the presets generate.
    pub fn recognize(&mut self, records: &[&Record]) {
        let Some(snapshot) = &mut self.snapshot else {
            return;
        };
        snapshot.recognized = true;
        let base = snapshot.ownership.base;
        for field in FIELDS {
            if *snapshot.ownership.family(field) == FamilyOwnership::Unknown
                && let Some((ownership, witness)) = reopen(field, base, &snapshot.bindings, records)
            {
                *snapshot.ownership.family_mut(field) = ownership;
                *snapshot.witness.family_mut(field) = witness;
            }
        }
        self.clear_matching_choices();
    }

    /// Take a record that is known to describe these bindings, such as a confirmed preset.
    pub fn restore(&mut self, info: &ModeInfo, record: Record) {
        self.replaced = None;
        self.refresh(info, None);
        if let Some(snapshot) = &mut self.snapshot
            && snapshot.ownership.base == record.ownership.base
        {
            snapshot.ownership = record.ownership;
            snapshot.witness = record.witness;
            snapshot.acknowledged = Witness::default();
        }
        self.clear_matching_choices();
    }

    /// Take over a plan that the server applied, ahead of the update that will show it.
    pub fn adopt(&mut self, plan: &RebindPlan) {
        let (Some(snapshot), Some(ownership)) = (&mut self.snapshot, &plan.ownership) else {
            return;
        };
        let replaced = snapshot.bindings.clone();
        for slot in &plan.edits.keys_to_unbind {
            snapshot.bindings.remove(slot);
        }
        for (mode, key, actions) in &plan.edits.keys_to_rebind {
            snapshot
                .bindings
                .insert((*mode, key.clone()), actions.clone());
        }
        self.replaced = (replaced != snapshot.bindings).then_some(replaced);
        snapshot.ownership = ownership.clone();
        snapshot.witness = plan.witness.clone();
        let bindings = &snapshot.bindings;
        snapshot
            .acknowledged
            .retain(|slot| bindings.contains_key(slot));
        snapshot.retain_owned();
        self.clear_matching_choices();
    }

    /// The server's bindings are not the snapshot's, so believe the next update as it is.
    pub fn refused(&mut self) {
        self.replaced = None;
    }

    /// The current ownership, as it can be remembered.
    pub fn record(&self) -> Option<Record> {
        self.snapshot.as_ref().map(|snapshot| Record {
            ownership: snapshot.ownership.clone(),
            witness: snapshot.witness.clone(),
        })
    }

    /// The client state that [`Self::plan`] works from.
    pub fn expected(&self) -> Option<ExpectedBindings> {
        let snapshot = self.snapshot.as_ref()?;
        let mut keybinds: Vec<(InputMode, Vec<_>)> = vec![];
        for ((mode, key), actions) in &snapshot.bindings {
            let binding = (key.clone(), actions.clone());
            match keybinds.last_mut() {
                Some((last, bindings)) if last == mode => bindings.push(binding),
                _ => keybinds.push((*mode, vec![binding])),
            }
        }
        Some(ExpectedBindings {
            session_name: snapshot.session_name.clone(),
            mode: snapshot.live,
            base_mode: snapshot.base_mode,
            kitty_keyboard: snapshot.kitty_keyboard,
            keybinds,
        })
    }

    /// Whether the user must say which bindings this family's leader has.
    pub fn unconfirmed(&self, field: ModifierField) -> bool {
        self.snapshot.as_ref().is_some_and(|snapshot| {
            matches!(
                snapshot.ownership.family(field),
                FamilyOwnership::Unknown | FamilyOwnership::LostLockedExit { .. }
            )
        })
    }

    /// The answers the user can give for an unconfirmed family, best first.
    pub fn choices(&self, field: ModifierField) -> Vec<Choice> {
        self.snapshot
            .as_ref()
            .filter(|_| self.unconfirmed(field))
            .map(|snapshot| {
                choices(
                    Family::new(field, snapshot.ownership.base),
                    &snapshot.bindings,
                )
            })
            .unwrap_or_default()
    }

    /// Take the user's answer for one family. The other family and its pending edit stay.
    pub fn confirm(&mut self, field: ModifierField, choice: &Choice) {
        if let Some(snapshot) = &mut self.snapshot {
            *snapshot.ownership.family_mut(field) = choice.ownership.clone();
            snapshot.acknowledge(field);
        }
        self.clear_matching_choices();
    }

    pub fn primary(&self) -> Option<&BTreeSet<KeyModifier>> {
        self.primary
            .as_ref()
            .map(|choice| &choice.modifiers)
            .or_else(|| self.current_modifiers(ModifierField::Primary))
    }

    pub fn secondary(&self) -> Option<&BTreeSet<KeyModifier>> {
        self.secondary
            .as_ref()
            .map(|choice| &choice.modifiers)
            .or_else(|| self.current_modifiers(ModifierField::Secondary))
    }

    pub fn unlock(&self) -> Option<&KeyWithModifier> {
        if self.unlock_first() {
            self.unlock
                .as_ref()
                .or_else(|| self.snapshot.as_ref()?.ownership.primary.leader())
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
        let baseline = self.current_modifiers(field).cloned().unwrap_or_default();
        let pending = self.pending_modifier(field);
        let mut choice = pending.take().unwrap_or_else(|| ModifierChoice {
            modifiers: baseline.clone(),
            baseline,
        });
        if !choice.modifiers.remove(&modifier) {
            choice.modifiers.insert(modifier);
        }
        *pending = (choice.modifiers != choice.baseline).then_some(choice);
    }

    pub fn begin_capture(&mut self) {
        self.capturing = self.unlock_first();
    }

    pub fn cancel_capture(&mut self) {
        self.capturing = false;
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
                    self.cancel_capture();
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
    /// writable slots, client, session name, live mode and base mode in the same
    /// serialized operation as the mutation. Queuing a bare RebindKeys cannot
    /// provide those guarantees. The caller also owns persistence, including
    /// wider save targets, earlier unsaved edits and deliberate saves of empty deltas.
    pub fn plan<'a>(
        &self,
        lookup: impl FnMut(InputMode, &KeyWithModifier) -> WriteTarget<'a>,
    ) -> Result<RebindPlan, Conflict> {
        if !self.is_dirty() {
            let record = self.record();
            return Ok(RebindPlan {
                edits: BindingEdits::default(),
                witness: record
                    .as_ref()
                    .map(|record| record.witness.clone())
                    .unwrap_or_default(),
                ownership: record.map(|record| record.ownership),
            });
        }
        let snapshot = self
            .snapshot
            .as_ref()
            .ok_or(Conflict::SnapshotUnavailable)?;
        let mut ownership = snapshot.ownership.clone();
        let mut changes = Changes::new(&snapshot.bindings);
        if let Some(primary) = &self.primary {
            let bare = ownership.primary.bare_key().unwrap_or(BareKey::Char('g'));
            let leader = KeyWithModifier::new_with_modifiers(bare, primary.modifiers.clone());
            // Include Select in a new preset layout only when secondary is known empty.
            let exclude_select = matches!(ownership.secondary, FamilyOwnership::Unknown)
                || self.secondary().is_some_and(|mods| !mods.is_empty());
            ownership.primary =
                Family::Primary.plan(&ownership.primary, leader, exclude_select, &mut changes)?;
        }
        if let Some(unlock) = &self.unlock {
            ownership.primary =
                Family::Unlock.plan(&ownership.primary, unlock.clone(), false, &mut changes)?;
        }
        if let Some(secondary) = &self.secondary {
            let bare = ownership.secondary.bare_key().unwrap_or(BareKey::Char('n'));
            ownership.secondary = Family::Secondary(ownership.base).plan(
                &ownership.secondary,
                KeyWithModifier::new_with_modifiers(bare, secondary.modifiers.clone()),
                false,
                &mut changes,
            )?;
        }
        let edits = changes.validate(lookup)?;
        let removed_exit = snapshot
            .ownership
            .primary
            .leader()
            .filter(|key| changes.removals.contains(&(Locked, (*key).clone())));
        let added_entry = edits
            .keys_to_rebind
            .iter()
            .find_map(|(mode, key, actions)| {
                (*mode != Locked && requests_locked(actions)).then_some(key)
            });
        if let Some(key) = removed_exit.or(added_entry) {
            changes.check_locked_exit(snapshot, key)?;
        }
        let mut witness = snapshot.witness.clone();
        witness.retain(|slot| {
            snapshot.bindings.contains_key(slot)
                && !changes.removals.contains(slot)
                && !changes.destinations.contains_key(slot)
        });
        Ok(RebindPlan {
            edits,
            ownership: Some(ownership),
            witness,
        })
    }

    /// [`Self::plan`] with the snapshot itself as the write target. The server verifies that
    /// nothing above the client's own bindings controls an edited slot.
    pub fn plan_live(&self) -> Result<RebindPlan, Conflict> {
        let bindings = self.snapshot.as_ref().map(|snapshot| &snapshot.bindings);
        self.plan(|mode, key| {
            WriteTarget::Unlayered(
                bindings
                    .and_then(|bindings| bindings.get(&(mode, key.clone())))
                    .map(Vec::as_slice),
            )
        })
    }

    pub fn unlock_first(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.ownership.base == Locked)
    }

    fn current_modifiers(&self, field: ModifierField) -> Option<&Modifiers> {
        let snapshot = self.snapshot.as_ref()?;
        let base = snapshot.ownership.base;
        let key = match field {
            ModifierField::Primary if base == Locked => None,
            ModifierField::Primary => snapshot.ownership.primary.leader(),
            ModifierField::Secondary => snapshot.ownership.secondary.leader(),
        };
        key.map(|key| &key.key_modifiers)
    }

    fn pending_modifier(&mut self, field: ModifierField) -> &mut Option<ModifierChoice> {
        match field {
            ModifierField::Primary => &mut self.primary,
            ModifierField::Secondary => &mut self.secondary,
        }
    }

    fn clear_matching_choices(&mut self) {
        for field in [ModifierField::Primary, ModifierField::Secondary] {
            let ownership = self.snapshot.as_ref().map(|snapshot| match field {
                ModifierField::Primary => &snapshot.ownership.primary,
                ModifierField::Secondary => &snapshot.ownership.secondary,
            });
            if matches!(ownership, Some(FamilyOwnership::Unknown)) {
                continue;
            }
            let baseline = self.current_modifiers(field).cloned().unwrap_or_default();
            let pending = self.pending_modifier(field);
            if let Some(choice) = pending {
                if choice.modifiers == baseline {
                    *pending = None;
                } else {
                    choice.baseline = baseline;
                }
            }
        }
        if self.unlock.as_ref().is_some_and(|pending| {
            self.snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.ownership.primary.leader())
                == Some(pending)
        }) {
            self.unlock = None;
        }
    }
}

pub(crate) fn bindings_of(info: &ModeInfo) -> Bindings {
    info.keybinds
        .iter()
        .flat_map(|(mode, bindings)| {
            bindings
                .iter()
                .map(move |(key, actions)| ((*mode, canonical(key.clone())), actions.clone()))
        })
        .collect()
}

const FIELDS: [ModifierField; 2] = [ModifierField::Primary, ModifierField::Secondary];

impl Snapshot {
    fn new(info: &ModeInfo, bindings: Bindings) -> Self {
        Self {
            live: info.mode,
            base_mode: info.base_mode,
            session_name: info.session_name.clone(),
            kitty_keyboard: info.capabilities.kitty_keyboard,
            bindings,
            ownership: ManagedOwnership {
                base: effective_default_mode(info),
                primary: FamilyOwnership::Unknown,
                secondary: FamilyOwnership::Unknown,
            },
            witness: Witness::default(),
            acknowledged: Witness::default(),
            recognized: false,
        }
    }

    /// Take everything but the bindings from an update.
    fn observe(&mut self, info: &ModeInfo) {
        self.live = info.mode;
        self.base_mode = info.base_mode;
        self.session_name.clone_from(&info.session_name);
        self.kitty_keyboard = info.capabilities.kitty_keyboard;
    }

    fn retain_owned(&mut self) {
        for field in FIELDS {
            Family::new(field, self.ownership.base)
                .retain_owned(&self.bindings, self.ownership.family_mut(field));
        }
    }

    /// Accept one family's ownership as the user's own selection.
    fn acknowledge(&mut self, field: ModifierField) {
        let (witness, acknowledged) = acknowledge(
            Family::new(field, self.ownership.base),
            &self.bindings,
            self.ownership.family(field),
        );
        *self.witness.family_mut(field) = witness;
        *self.acknowledged.family_mut(field) = acknowledged;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Family {
    Primary,
    Unlock,
    Secondary(InputMode),
}

impl Family {
    pub(crate) fn new(field: ModifierField, base: InputMode) -> Self {
        match field {
            ModifierField::Primary if base == Locked => Self::Unlock,
            ModifierField::Primary => Self::Primary,
            ModifierField::Secondary => Self::Secondary(base),
        }
    }

    /// Building a catalog is slow enough to notice when every lookup repeats it.
    fn catalog(self) -> &'static Catalog {
        static PRIMARY: OnceLock<Catalog> = OnceLock::new();
        static UNLOCK: OnceLock<Catalog> = OnceLock::new();
        static SECONDARY: [OnceLock<Catalog>; MODES.len()] =
            [const { OnceLock::new() }; MODES.len()];
        match self {
            Self::Primary => &PRIMARY,
            Self::Unlock => &UNLOCK,
            Self::Secondary(base) => {
                let index = MODES.iter().position(|mode| *mode == base);
                &SECONDARY[index.unwrap_or_default()]
            },
        }
        .get_or_init(|| self.build_catalog())
    }

    /// Whether one of the family's shortcuts has this action in this mode.
    pub(crate) fn uses(self, mode: InputMode, action: &Action) -> bool {
        self.catalog()
            .range((mode, ManagedKey::Leader)..)
            .take_while(|((candidate, _), _)| *candidate == mode)
            .any(|(_, candidate)| candidate == action)
    }

    /// The chords and actions of these slots under a leader.
    pub(crate) fn bindings(
        self,
        leader: &KeyWithModifier,
        slots: &ManagedSlots,
    ) -> BTreeMap<Slot, Action> {
        slots
            .iter()
            .filter_map(|slot| {
                let (key, action) = self.slot_action(*slot, Some(leader.bare_key))?;
                Some(((slot.0, self.key(Some(leader), key)?), action.clone()))
            })
            .collect()
    }

    fn slot_action(
        self,
        slot: (InputMode, ManagedKey),
        leader_bare: Option<BareKey>,
    ) -> Option<(ManagedKey, &'static Action)> {
        let catalog = self.catalog();
        let key = self.selected_key(catalog, slot, leader_bare);
        let action = match catalog.get(&(slot.0, key)) {
            Some(action) => action,
            // Preserve a confirmed selection so plan can report the mode conflict.
            None if matches!(self, Self::Secondary(_)) && key == ManagedKey::Leader => &NEW_PANE,
            None => return None,
        };
        Some((key, action))
    }

    fn build_catalog(self) -> Catalog {
        use ManagedKey::{Leader, Shortcut};

        let mut catalog = BTreeMap::new();
        for mode in MODES {
            let mut add = |key, action| {
                catalog.insert((mode, key), action);
            };
            match self {
                Self::Primary => {
                    add(Leader, toggle_action(mode));
                    if mode != Locked {
                        add(Shortcut(BareKey::Char('q')), Action::Quit);
                        for (target, ordinary, alternate) in PRIMARY_MODES {
                            for bare in [Some(ordinary), alternate].into_iter().flatten() {
                                add(Shortcut(BareKey::Char(bare)), primary_action(target, mode));
                            }
                        }
                    }
                },
                Self::Unlock => {
                    if toggle_mode(mode) {
                        add(Leader, toggle_action(mode));
                    }
                },
                Self::Secondary(base) => {
                    let ordinary = if base == Locked {
                        UNLOCK_SECONDARY_AMONG.contains(&mode)
                    } else {
                        !DEFAULT_SECONDARY_EXCEPT.contains(&mode)
                    };
                    if ordinary {
                        add(Leader, NEW_PANE);
                        for (bare, action) in ordinary_secondary() {
                            if mode != base || action != NEW_PANE {
                                add(Shortcut(bare), action);
                            }
                        }
                    }
                    if !NOTIFICATION_ACTIVATE_EXCEPT.contains(&mode) {
                        add(
                            Shortcut(BareKey::Char(NOTIFICATION_ACTIVATE_KEY)),
                            Action::ActivateLastNotification,
                        );
                    }
                    if let Some(action) = notification_return_action(mode) {
                        add(Shortcut(BareKey::Char(NOTIFICATION_RETURN_KEY)), action);
                    }
                },
            }
        }
        catalog
    }

    fn preset_slots(self, has_secondary: bool, equal: bool) -> ManagedSlots {
        use ManagedKey::{Leader, Shortcut};

        self.catalog()
            .keys()
            .copied()
            .filter(|(mode, key)| {
                if let Self::Secondary(base) = self {
                    return *key != Leader || *mode == base;
                }
                if self == Self::Unlock {
                    return true;
                }
                match key {
                    Leader | Shortcut(BareKey::Char('q')) => {
                        *mode == Locked || !default_lock_except(has_secondary).contains(mode)
                    },
                    Shortcut(BareKey::Char('n' | 'h')) => !equal,
                    Shortcut(BareKey::Char('r' | 'm')) => equal,
                    Shortcut(BareKey::Char('o')) => !equal || *mode != Tab,
                    _ => true,
                }
            })
            .collect()
    }

    fn selected_key(
        self,
        catalog: &Catalog,
        slot: (InputMode, ManagedKey),
        leader_bare: Option<BareKey>,
    ) -> ManagedKey {
        if matches!(self, Self::Secondary(_))
            && leader_bare.map(ManagedKey::Shortcut) == Some(slot.1)
            && !catalog.contains_key(&slot)
        {
            ManagedKey::Leader
        } else {
            slot.1
        }
    }

    fn key(self, leader: Option<&KeyWithModifier>, key: ManagedKey) -> Option<KeyWithModifier> {
        let leader = leader?;
        match key {
            ManagedKey::Leader => Some(leader.clone()),
            ManagedKey::Shortcut(bare_key) => {
                let notification = matches!(self, Self::Secondary(_))
                    && matches!(
                        bare_key,
                        BareKey::Char(NOTIFICATION_ACTIVATE_KEY | NOTIFICATION_RETURN_KEY)
                    );
                (!notification || !leader.key_modifiers.is_empty()).then(|| KeyWithModifier {
                    bare_key,
                    key_modifiers: leader.key_modifiers.clone(),
                })
            },
        }
    }

    /// Drop the slots that are not live. Losing a selected Locked exit this way is recorded.
    pub(crate) fn retain_owned(self, bindings: &Bindings, ownership: &mut FamilyOwnership) {
        let exit = (Locked, ManagedKey::Leader);
        let exits = |ownership: &FamilyOwnership| {
            matches!(self, Self::Primary | Self::Unlock)
                && matches!(
                    ownership,
                    FamilyOwnership::Selected { leader: Some(_), slots }
                    | FamilyOwnership::LostLockedExit { slots, .. }
                        if slots.contains(&exit)
                )
        };
        let expected_exit = exits(ownership);
        self.retain_live(bindings, ownership);
        if expected_exit
            && !exits(ownership)
            && let FamilyOwnership::Selected {
                leader: Some(leader),
                slots,
            } = ownership
        {
            *ownership = FamilyOwnership::LostLockedExit {
                leader: leader.clone(),
                slots: std::mem::take(slots),
            };
        }
    }

    /// Drop the slots that are not live, whichever they are.
    pub(crate) fn retain_live(self, bindings: &Bindings, ownership: &mut FamilyOwnership) {
        let (leader, slots) = match ownership {
            FamilyOwnership::Selected { leader, slots } => (leader.as_mut(), slots),
            FamilyOwnership::LostLockedExit { leader, slots } => (Some(leader), slots),
            _ => return,
        };
        let leader = leader.map(|key| {
            *key = canonical(key.clone());
            &*key
        });
        let mut has_active_slot = false;
        let mut has_binding = false;
        slots.retain(|slot| {
            let Some((key, action)) = self.slot_action(*slot, leader.map(|key| key.bare_key))
            else {
                return false;
            };
            let Some(key) = self.key(leader, key) else {
                return true;
            };
            has_active_slot = true;
            let retained = bindings
                .get(&(slot.0, key))
                .is_some_and(|actions| actions.as_slice() == std::slice::from_ref(action));
            has_binding |= retained;
            retained
        });
        if leader.is_some() && !has_binding && (has_active_slot || slots.is_empty()) {
            *ownership = FamilyOwnership::Unknown;
        }
    }

    fn plan(
        self,
        ownership: &FamilyOwnership,
        leader: KeyWithModifier,
        has_secondary: bool,
        changes: &mut Changes<'_>,
    ) -> Result<FamilyOwnership, Conflict> {
        use ManagedKey::Leader;

        let (old, slots) = match ownership {
            FamilyOwnership::Unknown => {
                return Err(Conflict::OwnershipRequired(
                    if matches!(self, Self::Secondary(_)) {
                        ModifierField::Secondary
                    } else {
                        ModifierField::Primary
                    },
                ))
            },
            FamilyOwnership::Absent => (None, self.preset_slots(has_secondary, false)),
            FamilyOwnership::Selected { leader, slots } => (leader.as_ref(), slots.clone()),
            FamilyOwnership::Inactive { slots, .. } => (None, slots.clone()),
            FamilyOwnership::LostLockedExit { leader, .. } => {
                let reason = match self {
                    Self::Primary => BindingConflict::MissingPrimaryAnchor,
                    Self::Unlock => BindingConflict::MissingToggleAnchor,
                    Self::Secondary(_) => {
                        return Err(Conflict::OwnershipRequired(ModifierField::Secondary))
                    },
                };
                return Err(binding_conflict((Locked, leader.clone()), reason));
            },
        };
        let new = (!leader.key_modifiers.is_empty()
            || matches!(self, Self::Unlock | Self::Secondary(Locked)))
        .then_some(&leader);
        if self == Self::Unlock {
            let old_exit = old.filter(|key| exit_key(key));
            let new_exit = new.filter(|key| exit_key(key));
            if let Some(key) = old_exit.or(new_exit)
                && let Some(mode) = MODES
                    .into_iter()
                    .find(|mode| toggle_mode(*mode) && !slots.contains(&(*mode, Leader)))
            {
                let (mode, reason) = if old_exit.is_some() {
                    (Locked, BindingConflict::AmbiguousToggle)
                } else {
                    (mode, BindingConflict::ModifiedExitNeedsCompleteToggle)
                };
                return Err(binding_conflict((mode, old.unwrap_or(key).clone()), reason));
            }
        }
        if matches!(self, Self::Primary | Self::Unlock)
            && let Some(key) = self.key(old, Leader).filter(plain_exit)
        {
            return Err(binding_conflict(
                (Locked, key),
                BindingConflict::ProtectedExit,
            ));
        }
        let catalog = self.catalog();
        for slot in &slots {
            let key = self.selected_key(catalog, *slot, Some(leader.bare_key));
            if let Some(action) = catalog.get(&(slot.0, key)) {
                changes.move_binding(
                    slot.0,
                    self.key(old, key),
                    self.key(new, key),
                    action.clone(),
                )?;
            } else if matches!(self, Self::Secondary(_)) && key == Leader {
                return Err(binding_conflict(
                    (slot.0, old.unwrap_or(&leader).clone()),
                    BindingConflict::UnsupportedNewPaneMode,
                ));
            }
        }
        Ok(if new.is_some() {
            FamilyOwnership::Selected {
                leader: Some(leader),
                slots,
            }
        } else {
            FamilyOwnership::Inactive {
                bare_key: leader.bare_key,
                slots,
            }
        })
    }
}

struct Changes<'a> {
    bindings: &'a Bindings,
    removals: BTreeSet<Slot>,
    destinations: BTreeMap<Slot, Action>,
}

impl<'a> Changes<'a> {
    fn new(bindings: &'a Bindings) -> Self {
        Self {
            bindings,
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
            self.removals.insert((mode, old));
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

    fn check_locked_exit(
        &self,
        snapshot: &Snapshot,
        key: &KeyWithModifier,
    ) -> Result<(), Conflict> {
        let session_name = snapshot.session_name.as_ref();
        // An exit counts only if this client's terminal can send its chord.
        let can_send = |key: &KeyWithModifier| {
            snapshot.kitty_keyboard == Some(true) || key.legacy_terminal_can_send()
        };
        let mut locked_reachable = snapshot.live == Locked;
        let mut has_exit = false;
        let final_bindings = self
            .bindings
            .iter()
            .filter(|(slot, _)| {
                !self.removals.contains(*slot) && !self.destinations.contains_key(*slot)
            })
            .map(|((mode, key), actions)| (*mode, key, actions.as_slice()))
            .chain(
                self.destinations
                    .iter()
                    .map(|((mode, key), action)| (*mode, key, std::slice::from_ref(action))),
            );
        for (mode, key, actions) in final_bindings {
            if mode == Locked {
                has_exit |= can_send(key) && has_attached_exit(actions, session_name);
            } else {
                locked_reachable |= requests_locked(actions);
            }
        }
        if locked_reachable && !has_exit {
            return Err(binding_conflict(
                (Locked, key.clone()),
                BindingConflict::LastLockedExit,
            ));
        }
        Ok(())
    }
}

fn requested_mode(action: &Action) -> Option<InputMode> {
    match action {
        Action::SwitchToMode { input_mode } | Action::SwitchModeForAllClients { input_mode } => {
            Some(*input_mode)
        },
        _ => None,
    }
}

fn requests_locked(actions: &[Action]) -> bool {
    actions
        .iter()
        .any(|action| requested_mode(action) == Some(Locked))
}

fn has_attached_exit(actions: &[Action], session_name: Option<&SessionName>) -> bool {
    let mut mode = Locked;
    let mut may_hold_palette_input = false;
    for action in actions {
        match action {
            Action::ToggleCommandPalette | Action::OpenAgents => {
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

pub(crate) fn exit_key(key: &KeyWithModifier) -> bool {
    matches!(key.bare_key, BareKey::Esc | BareKey::Enter)
}

pub(crate) fn plain_exit(key: &KeyWithModifier) -> bool {
    exit_key(key) && key.key_modifiers.is_empty()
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

fn toggle_mode(mode: InputMode) -> bool {
    mode == Locked || !UNLOCK_ENTRY_EXCEPT.contains(&mode)
}

pub(crate) fn toggle_action(mode: InputMode) -> Action {
    switch(if mode == Locked { Normal } else { Locked })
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

pub(crate) const NEW_PANE: Action = Action::NewPane {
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
