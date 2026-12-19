//! Which live bindings belong to the leaders the Configuration editor moves: recognizing them
//! when the editor opens, asking when that is not certain, and remembering them.

use crate::{
    configuration_presets::Preset,
    configuration_rebind::{
        bindings_of, plain_exit, toggle_action, Bindings, Family, FamilyOwnership, ManagedKey,
        ManagedOwnership, ManagedSlots, ModifierField, Modifiers, Slot, NEW_PANE,
    },
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use yinz_errors::prelude::*;
use yinz_plugin_sdk::{
    types::{
        data::{BareKey, InputMode, InputMode::*, KeyModifier, KeyWithModifier, ModeInfo},
        input::actions::Action,
        internal_ids::{ClientId, DataRevision, HostId},
        plugin_data::{
            AttrDef, DataRows, DataValue, EntityDef, FetchRequest, Mutation, Pred, REV_ABSENT,
        },
    },
    Error, Host, PluginCommand as Command, TypedReply,
};

/// Live bindings with a family's actions that the family does not own and that are known to be
/// unrelated. A binding in neither place means the ownership no longer describes the keymap.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Witness {
    pub(crate) primary: BTreeSet<Slot>,
    pub(crate) secondary: BTreeSet<Slot>,
}

impl Witness {
    pub(crate) fn family(&self, field: ModifierField) -> &BTreeSet<Slot> {
        match field {
            ModifierField::Primary => &self.primary,
            ModifierField::Secondary => &self.secondary,
        }
    }

    pub(crate) fn family_mut(&mut self, field: ModifierField) -> &mut BTreeSet<Slot> {
        match field {
            ModifierField::Primary => &mut self.primary,
            ModifierField::Secondary => &mut self.secondary,
        }
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&Slot) -> bool) {
        self.primary.retain(&mut keep);
        self.secondary.retain(keep);
    }
}

/// Ownership together with the evidence that it still describes a keymap.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub ownership: ManagedOwnership,
    pub witness: Witness,
}

/// The base modes whose preset layouts are known.
fn preset_base(base: InputMode) -> bool {
    matches!(base, Normal | Locked)
}

/// The bindings the generated KDL really gives each leader: `from_preset` without the few slots
/// that the same KDL binds to something else.
pub fn generated_slots(
    preset: Preset,
    primary: &Modifiers,
    secondary: &Modifiers,
) -> ManagedOwnership {
    use BareKey::{Char, Down, Left, Right, Up};
    use ManagedKey::{Leader, Shortcut};

    let only =
        |modifiers: &Modifiers, modifier| modifiers.len() == 1 && modifiers.contains(&modifier);
    let equal = !secondary.is_empty() && primary == secondary;
    let mut ownership = ManagedOwnership::from_preset(preset, primary, secondary);
    let mut remove = |field, rebound: &dyn Fn(InputMode, ManagedKey) -> bool| {
        if let FamilyOwnership::Selected { slots, .. } = ownership.family_mut(field) {
            slots.retain(|(mode, key)| !rebound(*mode, *key));
        }
    };
    match preset {
        Preset::Default => {
            remove(ModifierField::Primary, &|mode, key| {
                only(primary, KeyModifier::Shift)
                    && key == Shortcut(Char('h'))
                    && (mode == Resize || (mode == Tab && secondary.is_empty()))
            });
            remove(ModifierField::Secondary, &|mode, key| {
                let Shortcut(bare) = key else { return false };
                let navigation =
                    matches!(bare, Char('h' | 'j' | 'k' | 'l') | Left | Down | Up | Right);
                (mode == Scroll && navigation)
                    || (equal && mode != Tab && bare == Char('o'))
                    || (only(secondary, KeyModifier::Ctrl)
                        && bare == Char('f')
                        && (mode == Search || (mode == Scroll && !primary.is_empty())))
                    || (only(secondary, KeyModifier::Shift)
                        && ((mode == Resize && matches!(bare, Char('h' | 'j' | 'k' | 'l')))
                            || (mode == Pane && bare == Char('f'))))
            });
        },
        Preset::UnlockFirst => {
            remove(ModifierField::Primary, &|mode, key| {
                primary.is_empty() && mode == Tab && key == Leader
            });
            remove(ModifierField::Secondary, &|mode, key| {
                secondary.is_empty() && mode == Normal && key == Shortcut(Char('o'))
            });
        },
    }
    ownership
}

/// One layout a preset can give a leader.
struct Shape {
    /// The slots `from_preset` owns, which a move takes along when they are live.
    owns: ManagedSlots,
    generated: ManagedSlots,
    /// The secondary layout for a leader that is also the primary one.
    equal_secondary: bool,
}

fn shapes(family: Family, leader: &KeyWithModifier) -> Vec<Shape> {
    let modifiers = &leader.key_modifiers;
    let super_only = Modifiers::from([KeyModifier::Super]);
    let other = if *modifiers == super_only {
        Modifiers::from([KeyModifier::Alt])
    } else {
        super_only
    };
    let none = Modifiers::new();
    let shape = |preset, primary: &Modifiers, secondary: &Modifiers, field, equal_secondary| {
        let slots = |mut ownership: ManagedOwnership| match ownership.family_mut(field) {
            FamilyOwnership::Selected { slots, .. } => std::mem::take(slots),
            _ => ManagedSlots::new(),
        };
        Shape {
            owns: slots(ManagedOwnership::from_preset(preset, primary, secondary)),
            generated: slots(generated_slots(preset, primary, secondary)),
            equal_secondary,
        }
    };
    match family {
        Family::Primary => [&none, &other, modifiers]
            .map(|secondary| {
                shape(
                    Preset::Default,
                    modifiers,
                    secondary,
                    ModifierField::Primary,
                    false,
                )
            })
            .into(),
        Family::Unlock => {
            // Only a plain g is also a Tab shortcut.
            let primary = if leader.bare_key == BareKey::Char('g') {
                modifiers
            } else {
                &other
            };
            vec![shape(
                Preset::UnlockFirst,
                primary,
                &none,
                ModifierField::Primary,
                false,
            )]
        },
        Family::Secondary(Locked) => vec![shape(
            Preset::UnlockFirst,
            &other,
            modifiers,
            ModifierField::Secondary,
            false,
        )],
        Family::Secondary(_) => [(&none, false), (&other, false), (modifiers, true)]
            .map(|(primary, equal)| {
                shape(
                    Preset::Default,
                    primary,
                    modifiers,
                    ModifierField::Secondary,
                    equal,
                )
            })
            .into(),
    }
}

fn runs(bindings: &Bindings, slot: &Slot, action: &Action) -> bool {
    bindings
        .get(slot)
        .is_some_and(|actions| actions.as_slice() == std::slice::from_ref(action))
}

/// Live bindings whose whole action is one the family uses in that mode.
pub(crate) fn live_slots(family: Family, bindings: &Bindings) -> BTreeSet<Slot> {
    bindings
        .iter()
        .filter(|((mode, _), actions)| {
            matches!(actions.as_slice(), [action] if family.uses(*mode, action))
        })
        .map(|(slot, _)| slot.clone())
        .collect()
}

/// The chords an ownership names.
pub(crate) fn owned_slots(family: Family, ownership: &FamilyOwnership) -> BTreeMap<Slot, Action> {
    match ownership {
        FamilyOwnership::Selected {
            leader: Some(leader),
            slots,
        }
        | FamilyOwnership::LostLockedExit { leader, slots } => family.bindings(leader, slots),
        _ => BTreeMap::new(),
    }
}

/// Every preset binds these, whatever its leaders are.
fn cancel(bindings: &Bindings, slot: &Slot) -> bool {
    let (mode, key) = slot;
    matches!(mode, Select | EnterSearch | RenameTab | RenamePane)
        && key.bare_key == BareKey::Char('c')
        && key.key_modifiers == [KeyModifier::Ctrl].into()
        && bindings
            .get(slot)
            .is_some_and(|actions| matches!(actions.as_slice(), [Action::SwitchToMode { .. }]))
}

/// The preset's own leader key with the given modifiers.
fn preset_leader(family: Family, modifiers: Modifiers) -> KeyWithModifier {
    let bare = if matches!(family, Family::Secondary(_)) {
        'n'
    } else {
        'g'
    };
    KeyWithModifier::new_with_modifiers(BareKey::Char(bare), modifiers)
}

/// Whether a leader of this family can have no modifiers.
fn allows_bare(family: Family) -> bool {
    matches!(family, Family::Unlock | Family::Secondary(Locked))
}

/// A set of bindings that looks like another leader of the family.
#[derive(Debug)]
pub(crate) struct Group {
    leader: KeyWithModifier,
    pub(crate) slots: BTreeSet<Slot>,
}

/// The groups among `unowned` that look like a leader's bindings. A group counts all its slots,
/// but one wholly in `known` was judged before and is not reported.
pub(crate) fn family_shaped(
    family: Family,
    bindings: &Bindings,
    unowned: &BTreeSet<Slot>,
    known: &BTreeSet<Slot>,
) -> Vec<Group> {
    let mut groups = Vec::<Group>::new();
    let judged = |slots: &BTreeSet<Slot>| slots.iter().any(|slot| !known.contains(slot));
    let candidates: BTreeSet<_> = unowned
        .iter()
        .filter(|slot| !plain_exit(&slot.1) && !cancel(bindings, slot))
        .cloned()
        .collect();
    let half = |leader: &KeyWithModifier, slots: &BTreeSet<Slot>| {
        shapes(family, leader).iter().any(|shape| {
            let shape = family.bindings(leader, &shape.generated);
            let live = shape
                .iter()
                .filter(|(slot, action)| slots.contains(*slot) && runs(bindings, slot, action))
                .count();
            live * 2 > shape.len()
        })
    };

    if !matches!(family, Family::Secondary(_)) {
        let mut chords = BTreeMap::<KeyWithModifier, BTreeSet<Slot>>::new();
        for slot in &candidates {
            if runs(bindings, slot, &toggle_action(slot.0)) {
                chords
                    .entry(slot.1.clone())
                    .or_default()
                    .insert(slot.clone());
            }
        }
        for (leader, slots) in chords {
            let toggles = slots.len() > 1 && slots.iter().any(|(mode, _)| *mode == Locked);
            if judged(&slots) && (toggles || (family == Family::Unlock && half(&leader, &slots))) {
                groups.push(Group { leader, slots });
            }
        }
    }
    if family != Family::Unlock {
        let mut leaders = BTreeMap::<Modifiers, BTreeSet<Slot>>::new();
        for slot in candidates {
            if allows_bare(family) || !slot.1.key_modifiers.is_empty() {
                leaders
                    .entry(slot.1.key_modifiers.clone())
                    .or_default()
                    .insert(slot);
            }
        }
        for (modifiers, slots) in leaders {
            let leader = preset_leader(family, modifiers);
            if judged(&slots) && half(&leader, &slots) {
                // The whole set includes a toggle found above.
                groups.retain(|group| group.leader.key_modifiers != leader.key_modifiers);
                groups.push(Group { leader, slots });
            }
        }
    }
    groups
}

fn unowned(family: Family, bindings: &Bindings, ownership: &FamilyOwnership) -> BTreeSet<Slot> {
    let owned = owned_slots(family, ownership);
    let mut unowned = live_slots(family, bindings);
    unowned.retain(|slot| !owned.contains_key(slot));
    unowned
}

/// Take ownership established by inference or a preset. Fails when a second leader is live.
fn witness(
    family: Family,
    bindings: &Bindings,
    ownership: &FamilyOwnership,
) -> Option<BTreeSet<Slot>> {
    let unowned = unowned(family, bindings, ownership);
    family_shaped(family, bindings, &unowned, &BTreeSet::new())
        .is_empty()
        .then_some(unowned)
}

/// Take ownership the user selected: the unrelated slots, then those of other leaders.
pub(crate) fn acknowledge(
    family: Family,
    bindings: &Bindings,
    ownership: &FamilyOwnership,
) -> (BTreeSet<Slot>, BTreeSet<Slot>) {
    if *ownership == FamilyOwnership::Unknown {
        return Default::default();
    }
    let mut unrelated = unowned(family, bindings, ownership);
    let other: BTreeSet<_> = family_shaped(family, bindings, &unrelated, &BTreeSet::new())
        .into_iter()
        .flat_map(|group| group.slots)
        .collect();
    unrelated.retain(|slot| !other.contains(slot));
    (unrelated, other)
}

/// Recheck ownership the open editor already has. New unrelated slots join the witness; a new
/// leader ends the ownership.
pub(crate) fn recheck(
    family: Family,
    bindings: &Bindings,
    ownership: &mut FamilyOwnership,
    witness: &mut BTreeSet<Slot>,
    acknowledged: &mut BTreeSet<Slot>,
) {
    if *ownership != FamilyOwnership::Unknown {
        let unowned = unowned(family, bindings, ownership);
        let known = witness.union(acknowledged).cloned().collect();
        if family_shaped(family, bindings, &unowned, &known).is_empty() {
            witness.extend(
                unowned
                    .into_iter()
                    .filter(|slot| !acknowledged.contains(slot)),
            );
            return;
        }
        *ownership = FamilyOwnership::Unknown;
    }
    witness.clear();
    acknowledged.clear();
}

/// Whether a remembered family still describes the live bindings.
fn accepts(family: Family, bindings: &Bindings, record: &Record, field: ModifierField) -> bool {
    let ownership = record.ownership.family(field);
    let owned = owned_slots(family, ownership);
    let witness = record.witness.family(field);
    *ownership != FamilyOwnership::Unknown
        && owned
            .iter()
            .all(|(slot, action)| runs(bindings, slot, action))
        && live_slots(family, bindings)
            .iter()
            .all(|slot| owned.contains_key(slot) || witness.contains(slot))
}

/// Recognize a family from the layouts the presets generate.
fn infer(family: Family, bindings: &Bindings) -> FamilyOwnership {
    let live = live_slots(family, bindings);
    let leaders: BTreeSet<KeyWithModifier> = live
        .iter()
        .filter(|slot| !plain_exit(&slot.1))
        .filter_map(|(mode, key)| match family {
            Family::Unlock => (*mode == Locked).then(|| key.clone()),
            _ if key.key_modifiers.is_empty() && !allows_bare(family) => None,
            _ => Some(preset_leader(family, key.key_modifiers.clone())),
        })
        .collect();
    let mut found = None;
    for leader in leaders {
        let primary = preset_leader(Family::Primary, leader.key_modifiers.clone());
        let owned = shapes(family, &leader)
            .into_iter()
            .filter(|shape| {
                !shape.equal_secondary
                    || runs(bindings, &(Locked, primary.clone()), &toggle_action(Locked))
            })
            .filter(|shape| {
                family
                    .bindings(&leader, &shape.generated)
                    .iter()
                    .all(|(slot, action)| runs(bindings, slot, action))
            })
            .map(|shape| {
                let mut ownership = FamilyOwnership::Selected {
                    leader: Some(leader.clone()),
                    slots: shape.owns,
                };
                family.retain_owned(bindings, &mut ownership);
                ownership
            })
            // Layouts of one leader can contain each other.
            .max_by_key(|ownership| owned_slots(family, ownership).len());
        if let Some(owned) = owned
            && found.replace(owned).is_some()
        {
            return FamilyOwnership::Unknown;
        }
    }
    match found {
        Some(ownership) => ownership,
        None if !allows_bare(family)
            && live
                .iter()
                .all(|slot| slot.1.key_modifiers.is_empty() || cancel(bindings, slot)) =>
        {
            FamilyOwnership::Absent
        },
        None => FamilyOwnership::Unknown,
    }
}

/// Decide an unknown family from the first remembered record that still fits, else from the
/// preset layouts.
pub(crate) fn reopen(
    field: ModifierField,
    base: InputMode,
    bindings: &Bindings,
    records: &[&Record],
) -> Option<(FamilyOwnership, BTreeSet<Slot>)> {
    let family = Family::new(field, base);
    if let Some(record) = records
        .iter()
        .find(|record| record.ownership.base == base && accepts(family, bindings, record, field))
    {
        return Some((
            record.ownership.family(field).clone(),
            record.witness.family(field).clone(),
        ));
    }
    if !preset_base(base) {
        return None;
    }
    let ownership = infer(family, bindings);
    let witness = witness(family, bindings, &ownership)?;
    (ownership != FamilyOwnership::Unknown).then_some((ownership, witness))
}

/// A preset that was sent to the server and is not live yet.
#[derive(Clone, Debug)]
pub struct PendingPreset {
    pub preset: Preset,
    pub primary: Modifiers,
    pub secondary: Modifiers,
}

impl PendingPreset {
    /// The ownership of this preset, once the client's bindings show that it is live.
    pub fn confirm(&self, info: &ModeInfo) -> Option<Record> {
        let mut ownership =
            ManagedOwnership::from_preset(self.preset, &self.primary, &self.secondary);
        if crate::common_ui::effective_default_mode(info) != ownership.base {
            return None;
        }
        let generated = generated_slots(self.preset, &self.primary, &self.secondary);
        let bindings = bindings_of(info);
        let mut confirmed = Witness::default();
        for field in [ModifierField::Primary, ModifierField::Secondary] {
            let family = Family::new(field, ownership.base);
            if !owned_slots(family, generated.family(field))
                .iter()
                .all(|(slot, action)| runs(&bindings, slot, action))
            {
                return None;
            }
            let owned = ownership.family_mut(field);
            family.retain_owned(&bindings, owned);
            *confirmed.family_mut(field) = witness(family, &bindings, owned)?;
        }
        Some(Record {
            ownership,
            witness: confirmed,
        })
    }
}

/// A shortcut of the closest preset layout that a choice leaves out.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Excluded {
    pub mode: InputMode,
    pub key: KeyWithModifier,
    pub reason: Exclusion,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Exclusion {
    NotBound,
    OtherAction,
}

/// One answer to "which of these is the leader?".
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Choice {
    /// `None` means that the keymap has no such leader.
    pub leader: Option<KeyWithModifier>,
    pub ownership: FamilyOwnership,
    /// The bindings the leader would manage.
    pub manages: BTreeSet<Slot>,
    pub excluded: Vec<Excluded>,
    /// Bindings with the family's actions that stay as they are, without the ones under
    /// `other_leaders`.
    pub stays: BTreeSet<Slot>,
    pub other_leaders: Vec<KeyWithModifier>,
}

/// The choices for a family whose ownership is not certain, best first.
pub(crate) fn choices(family: Family, bindings: &Bindings) -> Vec<Choice> {
    let live = live_slots(family, bindings);
    let leader_action = |mode| {
        if matches!(family, Family::Secondary(_)) {
            NEW_PANE
        } else {
            toggle_action(mode)
        }
    };
    // Plain Esc and Enter and the cancel keys are the same in every keymap, as are the plain
    // keys of the modes that a leader opens.
    let worth_naming = |slot: &Slot| {
        !plain_exit(&slot.1)
            && !cancel(bindings, slot)
            && (allows_bare(family)
                || !slot.1.key_modifiers.is_empty()
                || runs(bindings, slot, &leader_action(slot.0)))
    };
    let named: BTreeSet<_> = live
        .iter()
        .filter(|slot| worth_naming(slot))
        .cloned()
        .collect();
    let mut leaders: BTreeSet<_> = named
        .iter()
        .filter(|slot| runs(bindings, slot, &leader_action(slot.0)))
        .map(|slot| slot.1.clone())
        .collect();
    if family != Family::Unlock {
        let used: BTreeSet<_> = leaders
            .iter()
            .map(|leader| leader.key_modifiers.clone())
            .collect();
        leaders.extend(
            named
                .iter()
                .map(|slot| slot.1.key_modifiers.clone())
                .filter(|modifiers| {
                    !used.contains(modifiers) && (allows_bare(family) || !modifiers.is_empty())
                })
                .map(|modifiers| preset_leader(family, modifiers)),
        );
    }

    let describe = |leader: KeyWithModifier| {
        shapes(family, &leader)
            .into_iter()
            .filter_map(|shape| {
                let mut slots = shape.owns;
                // A New Pane chord on another key is a leader in each mode that binds it.
                if leader.bare_key != BareKey::Char('n')
                    && let Family::Secondary(_) = family
                {
                    slots.extend(
                        named
                            .iter()
                            .filter(|slot| slot.1 == leader && runs(bindings, slot, &NEW_PANE))
                            .map(|slot| (slot.0, ManagedKey::Leader)),
                    );
                }
                let mut ownership = FamilyOwnership::Selected {
                    leader: Some(leader.clone()),
                    slots,
                };
                // The user is choosing among what is live, so a missing exit is an exclusion.
                family.retain_live(bindings, &mut ownership);
                let manages: BTreeSet<_> = owned_slots(family, &ownership).into_keys().collect();
                let excluded: Vec<_> = family
                    .bindings(&leader, &shape.generated)
                    .into_keys()
                    .filter(|slot| !manages.contains(slot))
                    .map(|slot| Excluded {
                        reason: if bindings.contains_key(&slot) {
                            Exclusion::OtherAction
                        } else {
                            Exclusion::NotBound
                        },
                        mode: slot.0,
                        key: slot.1,
                    })
                    .collect();
                (!manages.is_empty()).then_some((ownership, manages, excluded))
            })
            .min_by_key(|(_, manages, excluded)| (std::cmp::Reverse(manages.len()), excluded.len()))
            .map(|(ownership, manages, excluded)| {
                let unowned = live.difference(&manages).cloned().collect();
                let others = family_shaped(family, bindings, &unowned, &BTreeSet::new());
                Choice {
                    leader: Some(leader),
                    ownership,
                    stays: named
                        .difference(&manages)
                        .filter(|slot| others.iter().all(|group| !group.slots.contains(slot)))
                        .cloned()
                        .collect(),
                    manages,
                    excluded,
                    other_leaders: others.into_iter().map(|group| group.leader).collect(),
                }
            })
    };
    let mut choices: Vec<_> = leaders.into_iter().filter_map(describe).collect();
    choices.sort_by_key(|choice| std::cmp::Reverse(choice.manages.len()));
    if family_shaped(family, bindings, &live, &BTreeSet::new()).is_empty() {
        choices.push(Choice {
            leader: None,
            ownership: FamilyOwnership::Absent,
            manages: BTreeSet::new(),
            excluded: vec![],
            stays: named,
            other_leaders: vec![],
        });
    }
    choices
}

pub(crate) const ENTITY: &str = "configuration_ownership";

pub(crate) fn entity() -> EntityDef {
    EntityDef::new(ENTITY, 1)
        .attr(AttrDef::text("kind").required())
        .attr(AttrDef::text("host_id").indexed().required())
        .attr(AttrDef::text("yinz_session_name"))
        .attr(AttrDef::int("client_id"))
        .attr(AttrDef::text("record").required())
}

/// Which record a row holds. A client's own bindings can differ from the saved ones.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Client,
    /// What the managed configuration file holds, for later sessions.
    Saved,
}

#[derive(Debug)]
struct Row {
    /// `REV_ABSENT` when the store had no row.
    rev: DataRevision,
    /// `None` for an absent or unreadable record.
    record: Option<Record>,
}

/// The plugin's private record of leader ownership.
#[derive(Debug, Default)]
pub struct OwnershipStore {
    host_id: HostId,
    client_id: ClientId,
    defined: bool,
    rows: BTreeMap<String, Row>,
}

impl OwnershipStore {
    pub fn new(host_id: HostId, client_id: ClientId) -> Self {
        Self {
            host_id,
            client_id,
            ..Self::default()
        }
    }

    /// Nothing is remembered for an unidentified host or session.
    fn session(&self, info: &ModeInfo) -> Option<String> {
        let session = info.session_name.as_ref()?.as_str();
        (!self.host_id.as_str().is_empty() && !session.is_empty()).then(|| session.to_owned())
    }

    fn uid(&self, kind: Kind, session: &str) -> String {
        let (host, client) = (&self.host_id, self.client_id);
        // JSON keeps a separator inside a name from joining two keys.
        match kind {
            Kind::Client => serde_json::json!(["client", host, session, client]).to_string(),
            Kind::Saved => serde_json::json!(["saved", host]).to_string(),
        }
    }

    /// The remembered records for this client, in the order to try them.
    pub fn records(&mut self, info: &ModeInfo, host: &mut Host<'_>) -> Result<Vec<Record>> {
        let Some(session) = self.session(info) else {
            return Ok(vec![]);
        };
        let mut records = vec![];
        for kind in [Kind::Client, Kind::Saved] {
            let uid = self.uid(kind, &session);
            if !self.rows.contains_key(&uid) {
                let row = self.read(&uid, host)?;
                self.rows.insert(uid.clone(), row);
            }
            records.extend(self.rows.get(&uid).and_then(|row| row.record.clone()));
        }
        Ok(records)
    }

    /// Remember an ownership that is live. `saved` also records it for later sessions.
    /// On an error it is only known to this editor.
    pub fn remember(
        &mut self,
        record: &Record,
        saved: bool,
        info: &ModeInfo,
        host: &mut Host<'_>,
    ) -> Result<()> {
        let Some(session) = self.session(info) else {
            return Ok(());
        };
        // One row that cannot be written must not keep the other from being written.
        let client = self.write(Kind::Client, &session, record, info, host);
        if saved {
            self.write(Kind::Saved, &session, record, info, host)?;
        }
        client
    }

    fn write(
        &mut self,
        kind: Kind,
        session: &str,
        record: &Record,
        info: &ModeInfo,
        host: &mut Host<'_>,
    ) -> Result<()> {
        let uid = self.uid(kind, session);
        let rev = match self.rows.get(&uid) {
            Some(row) => row.rev,
            None => {
                let row = self.read(&uid, host)?;
                let rev = row.rev;
                self.rows.insert(uid.clone(), row);
                rev
            },
        };
        match self.put(kind, &uid, session, record, rev, host) {
            Err(Error::Host(message)) if message.starts_with("data conflict: ") => {
                let row = self.read(&uid, host)?;
                let fits = row
                    .record
                    .as_ref()
                    .is_some_and(|other| describes(other, info, &record.ownership));
                let rev = row.rev;
                self.rows.insert(uid.clone(), row);
                if !fits {
                    self.put(kind, &uid, session, record, rev, host)
                        .context("writing the leader record again")?;
                }
                Ok(())
            },
            result => result.context("writing the leader record"),
        }
    }

    fn define(&mut self, host: &mut Host<'_>) -> Result<()> {
        if !self.defined {
            host.command(Command::DataDefineEntity {
                namespace: None,
                def: entity(),
                allow_destructive: false,
            })
            .context("preparing the leader records")?;
            self.defined = true;
        }
        Ok(())
    }

    fn read(&mut self, uid: &str, host: &mut Host<'_>) -> Result<Row> {
        self.define(host)?;
        let request = FetchRequest::entity(ENTITY)
            .filter(Pred::eq("uid", uid))
            .select(["rev", "record"]);
        let rows = host
            .call(Command::DataFetch { request }, |reply| match reply {
                TypedReply::DataFetch(rows) => Some(rows),
                _ => None,
            })
            .context("reading the leader record")?;
        Ok(decode(&rows))
    }

    fn put(
        &mut self,
        kind: Kind,
        uid: &str,
        session: &str,
        record: &Record,
        rev: DataRevision,
        host: &mut Host<'_>,
    ) -> std::result::Result<(), Error> {
        let text =
            serde_json::to_string(record).map_err(|error| Error::Local(error.to_string()))?;
        let mut row = Mutation::put(ENTITY)
            .uid(uid)
            .set("host_id", &self.host_id)
            .set("record", text)
            .expect_rev(rev);
        row = match kind {
            Kind::Client => row
                .set("kind", "client")
                .set("yinz_session_name", session)
                .set("client_id", i64::from(self.client_id.get())),
            Kind::Saved => row.set("kind", "saved"),
        };
        host.call(
            Command::DataApply {
                namespace: None,
                mutations: vec![row.build()],
            },
            |reply| match reply {
                TypedReply::DataApply(report) => Some(report),
                _ => None,
            },
        )?;
        // A guarded write gives the row the revision after the one it names.
        self.rows.insert(
            uid.to_owned(),
            Row {
                rev: DataRevision::new(rev.get() + 1),
                record: Some(record.clone()),
            },
        );
        Ok(())
    }
}

fn decode(rows: &DataRows) -> Row {
    let row = rows.rows.first();
    let rev = row.and_then(|row| match rows.get(row, "rev") {
        Some(DataValue::Int(rev)) => Some(DataRevision::new(*rev)),
        _ => None,
    });
    Row {
        rev: rev.unwrap_or(REV_ABSENT),
        record: row.and_then(|row| match rows.get(row, "record") {
            Some(DataValue::Text(text)) => serde_json::from_str(text).ok(),
            _ => None,
        }),
    }
}

/// Whether a record describes the live bindings as well as `known` does: every family that is
/// known there must also pass here.
fn describes(record: &Record, info: &ModeInfo, known: &ManagedOwnership) -> bool {
    let bindings = bindings_of(info);
    record.ownership.base == known.base
        && [ModifierField::Primary, ModifierField::Secondary]
            .into_iter()
            .filter(|field| *known.family(*field) != FamilyOwnership::Unknown)
            .all(|field| accepts(Family::new(field, known.base), &bindings, record, field))
}

#[cfg(test)]
#[path = "unit/configuration_ownership.rs"]
mod tests;
