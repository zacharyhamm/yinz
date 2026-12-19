use super::*;
use yinz_plugin_sdk::types::data::PluginCapabilities;
use KeyModifier::{Alt, Ctrl, Shift, Super};

fn key(text: &str) -> KeyWithModifier {
    text.parse().unwrap()
}

fn info(base: InputMode, bindings: &[(InputMode, &str, Vec<Action>)]) -> ModeInfo {
    let mut by_mode = BTreeMap::<_, Vec<_>>::new();
    for (mode, text, actions) in bindings {
        by_mode
            .entry(*mode)
            .or_default()
            .push((key(text), actions.clone()));
    }
    ModeInfo {
        base_mode: Some(base),
        mode: base,
        keybinds: by_mode.into_iter().collect(),
        capabilities: PluginCapabilities {
            kitty_keyboard: Some(true),
            ..Default::default()
        },
        ..ModeInfo::default()
    }
}

fn plan(draft: &RebindDraft) -> Result<BindingEdits, Conflict> {
    let bindings = &draft.snapshot.as_ref().unwrap().bindings;
    draft
        .plan(|mode, key| {
            WriteTarget::Unlayered(bindings.get(&(mode, key.clone())).map(Vec::as_slice))
        })
        .map(|plan| plan.edits)
}

fn to_super(draft: &mut RebindDraft) {
    draft.toggle_modifier(ModifierField::Secondary, Alt);
    draft.toggle_modifier(ModifierField::Secondary, Super);
}

#[test]
fn refresh_tracks_values_and_resets_for_a_new_base() {
    let mut draft = RebindDraft::default();
    assert_eq!(
        (draft.primary(), draft.secondary(), draft.unlock()),
        (None, None, None)
    );
    assert_eq!(
        draft.plan(|_, _| panic!("clean draft needs no authority")),
        Ok(RebindPlan {
            edits: BindingEdits::default(),
            ownership: None,
            witness: Witness::default(),
        })
    );
    draft.toggle_modifier(ModifierField::Secondary, Alt);
    assert_eq!(
        draft.plan(|_, _| WriteTarget::Unknown),
        Err(Conflict::SnapshotUnavailable)
    );
    draft.toggle_modifier(ModifierField::Secondary, Alt);
    assert!(!draft.is_dirty());

    draft.refresh(&info(Normal, &[]), None);
    for field in [ModifierField::Primary, ModifierField::Secondary] {
        draft.toggle_modifier(field, Alt);
        assert_eq!(
            draft.plan(|_, _| panic!("unknown ownership needs selection")),
            Err(Conflict::OwnershipRequired(field))
        );
        draft.toggle_modifier(field, Alt);
        assert!(!draft.is_dirty());
        assert_eq!(
            draft
                .plan(|_, _| panic!("clean draft needs no authority"))
                .unwrap()
                .edits,
            BindingEdits::default()
        );
    }

    let mut normal = info(
        Normal,
        &[
            (Locked, "Ctrl g", vec![switch(Normal)]),
            (Normal, "Ctrl g", vec![switch(Locked)]),
            (Normal, "Alt n", vec![NEW_PANE]),
            (Pane, "Alt f", vec![Action::ToggleFloatingPanes]),
        ],
    );
    draft.refresh(
        &normal,
        Some(ManagedOwnership::from_preset(
            Preset::Default,
            &[Ctrl].into(),
            &[Alt].into(),
        )),
    );
    assert_eq!(draft.primary(), Some(&[Ctrl].into()));
    assert_eq!(draft.secondary(), Some(&[Alt].into()));
    to_super(&mut draft);

    normal = info(
        Normal,
        &[
            (Locked, "Shift g", vec![switch(Normal)]),
            (Normal, "Shift g", vec![switch(Locked)]),
            (Normal, "Ctrl n", vec![NEW_PANE]),
            (Pane, "Ctrl f", vec![Action::ToggleFloatingPanes]),
        ],
    );
    normal.mode = Pane;
    draft.refresh(
        &normal,
        Some(ManagedOwnership::from_preset(
            Preset::Default,
            &[Shift].into(),
            &[Ctrl].into(),
        )),
    );
    assert!(draft.is_dirty());
    assert_eq!(draft.primary(), Some(&[Shift].into()));
    assert_eq!(draft.secondary(), Some(&[Super].into()));

    draft.refresh(
        &info(
            Normal,
            &[
                (Normal, "Super n", vec![NEW_PANE]),
                (Pane, "Super f", vec![Action::ToggleFloatingPanes]),
            ],
        ),
        Some(ManagedOwnership::from_preset(
            Preset::Default,
            &Modifiers::new(),
            &[Super].into(),
        )),
    );
    assert_eq!(draft.primary(), None);
    assert_eq!(draft.secondary(), Some(&[Super].into()));
    assert!(!draft.is_dirty());

    draft.toggle_modifier(ModifierField::Primary, Shift);
    draft.refresh(
        &info(
            Locked,
            &[
                (Locked, "Alt g", vec![switch(Normal)]),
                (Normal, "Alt g", vec![switch(Locked)]),
            ],
        ),
        Some(ManagedOwnership::from_preset(
            Preset::UnlockFirst,
            &[Alt].into(),
            &Modifiers::new(),
        )),
    );
    assert!(!draft.is_dirty());
    assert_eq!(draft.unlock(), Some(&key("Alt g")));
    draft.begin_capture();
    draft.refresh(
        &normal,
        Some(ManagedOwnership::from_preset(
            Preset::Default,
            &[Shift].into(),
            &[Ctrl].into(),
        )),
    );
    assert!(!draft.is_capturing());
    assert_eq!(draft.secondary(), Some(&[Ctrl].into()));
}

#[test]
fn capture_and_editor_intents_use_exact_modifiers() {
    let mut draft = RebindDraft::default();
    draft.refresh(
        &info(
            Locked,
            &[
                (Locked, "Ctrl g", vec![switch(Normal)]),
                (Normal, "Ctrl g", vec![switch(Locked)]),
            ],
        ),
        Some(ManagedOwnership::from_preset(
            Preset::UnlockFirst,
            &[Ctrl].into(),
            &Modifiers::new(),
        )),
    );
    assert_eq!(draft.key(key("Enter")), Some(Intent::Apply));
    assert_eq!(draft.key(key("Ctrl a")), Some(Intent::Save));
    assert_eq!(draft.key(key("Ctrl c")), Some(Intent::Reset));
    assert_eq!(draft.key(key("Esc")), Some(Intent::Close));
    for chord in [
        "Ctrl Shift a",
        "Ctrl A",
        "Ctrl Alt c",
        "Shift Esc",
        "Alt Enter",
        "a",
    ] {
        assert_eq!(draft.key(key(chord)), None, "{chord}");
    }

    draft.begin_capture();
    assert_eq!(draft.key(key("Enter")), Some(Intent::ReservedExit));
    assert!(draft.is_capturing());
    assert!(!draft.is_dirty());
    assert_eq!(draft.key(key("Esc")), Some(Intent::CaptureCancelled));
    assert!(!draft.is_capturing());
    assert!(!draft.is_dirty());

    for chord in ["Alt Esc", "Alt Enter", "Ctrl a", "Ctrl c", "Down"] {
        draft.begin_capture();
        assert_eq!(draft.key(key(chord)), Some(Intent::Captured));
        assert!(!draft.is_capturing());
        assert_eq!(draft.unlock(), Some(&key(chord)));
        assert!(draft.is_dirty());
    }
    draft.begin_capture();
    draft.reset();
    assert!(!draft.is_capturing());
    assert!(!draft.is_dirty());
    assert_eq!(draft.unlock(), Some(&key("Ctrl g")));
    draft.begin_capture();
    assert_eq!(draft.key(key("Ctrl g")), Some(Intent::Captured));
    assert!(!draft.is_dirty());
}

#[test]
fn canonical_refresh_and_delta_preserve_independent_and_ordered_actions() {
    let mut draft = RebindDraft::default();
    let fixture = |anchor| {
        info(
            Normal,
            &[
                (Normal, anchor, vec![NEW_PANE]),
                (
                    Normal,
                    "Alt Shift a",
                    vec![Action::ActivateLastNotification],
                ),
                (Normal, "Alt U", vec![Action::ReturnFromNotification]),
                (
                    Normal,
                    "Alt Shift f",
                    vec![Action::ToggleFloatingPanes, Action::NoOp],
                ),
                (Normal, "Alt Shift i", vec![Action::Quit]),
                (RenamePane, "Alt Shift u", vec![Action::NoOp]),
                (RenamePane, "Alt u", vec![Action::NoOp]),
                (Normal, "Alt a", vec![Action::ActivateLastNotification]),
            ],
        )
    };
    draft.refresh(
        &fixture("Alt N"),
        Some(ManagedOwnership::from_preset(
            Preset::Default,
            &Modifiers::new(),
            &[Alt, Shift].into(),
        )),
    );
    assert_eq!(draft.secondary(), Some(&[Alt, Shift].into()));
    draft.refresh(&fixture("Alt Shift n"), None);
    assert!(!draft.is_dirty());

    draft.toggle_modifier(ModifierField::Secondary, Alt);
    let edits = plan(&draft).unwrap();
    assert_eq!(
        edits.keys_to_unbind,
        vec![
            (Normal, key("Alt Shift a")),
            (Normal, key("Alt Shift n")),
            (Normal, key("Alt Shift u")),
            (RenamePane, key("Alt Shift u")),
        ]
    );
    assert_eq!(
        edits.keys_to_rebind,
        vec![
            (
                Normal,
                key("Shift a"),
                vec![Action::ActivateLastNotification]
            ),
            (Normal, key("Shift n"), vec![NEW_PANE]),
            (Normal, key("Shift u"), vec![Action::ReturnFromNotification]),
            (RenamePane, key("Shift u"), vec![Action::NoOp]),
        ]
    );
}

#[test]
fn occupied_destinations_require_exact_actions_and_authority() {
    let mut draft = RebindDraft::default();
    let fixture = |actions| {
        info(
            Normal,
            &[
                (Normal, "Alt n", vec![NEW_PANE]),
                (Normal, "Alt f", vec![Action::ToggleFloatingPanes]),
                (Normal, "Super f", actions),
            ],
        )
    };
    draft.refresh(
        &fixture(vec![Action::ToggleFloatingPanes, Action::NoOp]),
        Some(ManagedOwnership::from_preset(
            Preset::Default,
            &Modifiers::new(),
            &[Alt].into(),
        )),
    );
    to_super(&mut draft);
    assert_eq!(
        plan(&draft),
        Err(binding_conflict(
            (Normal, key("Super f")),
            BindingConflict::Occupied {
                existing: vec![Action::ToggleFloatingPanes, Action::NoOp],
                proposed: Action::ToggleFloatingPanes,
            },
        ))
    );
    assert!(draft.is_dirty());
    draft.refresh(&fixture(vec![Action::ToggleFloatingPanes]), None);
    assert_eq!(
        plan(&draft),
        Err(binding_conflict(
            (Normal, key("Super f")),
            BindingConflict::AlreadyBound
        ))
    );
    assert!(draft.is_dirty());
}

#[test]
fn competing_families_conflict_and_identical_proposals_collapse() {
    let mut draft = RebindDraft::default();
    draft.refresh(
        &info(
            Normal,
            &[
                (Locked, "Ctrl G", vec![switch(Normal)]),
                (Normal, "Ctrl G", vec![switch(Locked)]),
                (Normal, "Ctrl Shift n", vec![switch(Resize)]),
                (Normal, "Alt N", vec![NEW_PANE]),
                (Pane, "Alt Shift f", vec![Action::ToggleFloatingPanes]),
            ],
        ),
        Some(ManagedOwnership::from_preset(
            Preset::Default,
            &[Ctrl, Shift].into(),
            &[Alt, Shift].into(),
        )),
    );
    draft.toggle_modifier(ModifierField::Primary, Ctrl);
    draft.toggle_modifier(ModifierField::Primary, Super);
    to_super(&mut draft);
    assert_eq!(
        plan(&draft),
        Err(binding_conflict(
            (Normal, key("Super N")),
            BindingConflict::CompetingDestinations {
                first: switch(Resize),
                second: NEW_PANE
            },
        ))
    );

    let bindings = BTreeMap::new();
    let mut changes = Changes::new(&bindings);
    for chord in ["Super N", "Super Shift n"] {
        changes
            .move_binding(Normal, None, Some(canonical(key(chord))), NEW_PANE)
            .unwrap();
    }
    assert_eq!(
        changes
            .validate(|_, _| WriteTarget::Unlayered(None))
            .unwrap()
            .keys_to_rebind,
        [(Normal, key("Super Shift n"), vec![NEW_PANE])]
    );
}

#[test]
fn unknown_masked_and_mismatching_targets_reject_the_whole_delta() {
    let mut draft = RebindDraft::default();
    draft.refresh(
        &info(
            Normal,
            &[
                (Normal, "Alt n", vec![NEW_PANE]),
                (Pane, "Alt f", vec![Action::ToggleFloatingPanes]),
            ],
        ),
        Some(ManagedOwnership::from_preset(
            Preset::Default,
            &Modifiers::new(),
            &[Alt].into(),
        )),
    );
    to_super(&mut draft);
    let runtime = [Action::TogglePaneFrames];
    for (chord, target, reason) in [
        (
            "Alt n",
            WriteTarget::Unknown,
            BindingConflict::WriteTargetUnavailable,
        ),
        ("Alt n", WriteTarget::Layered, BindingConflict::Layered),
        ("Super n", WriteTarget::Layered, BindingConflict::Layered),
        (
            "Alt n",
            WriteTarget::Unlayered(Some(&runtime)),
            BindingConflict::UnderlayMismatch {
                effective: Some(vec![NEW_PANE]),
                underlay: Some(runtime.to_vec()),
            },
        ),
        (
            "Super n",
            WriteTarget::Unlayered(Some(&runtime)),
            BindingConflict::UnderlayMismatch {
                effective: None,
                underlay: Some(runtime.to_vec()),
            },
        ),
    ] {
        assert_eq!(
            draft.plan(|mode, candidate| {
                if mode == Normal && *candidate == key(chord) {
                    target
                } else {
                    let bindings = &draft.snapshot.as_ref().unwrap().bindings;
                    WriteTarget::Unlayered(
                        bindings.get(&(mode, candidate.clone())).map(Vec::as_slice),
                    )
                }
            }),
            Err(binding_conflict((Normal, key(chord)), reason))
        );
        assert!(draft.is_dirty());
    }
    let edits = plan(&draft).unwrap();
    assert_eq!(
        edits.keys_to_unbind,
        [(Normal, key("Alt n")), (Pane, key("Alt f"))]
    );
    assert_eq!(
        edits.keys_to_rebind,
        [
            (Normal, key("Super n"), vec![NEW_PANE]),
            (Pane, key("Super f"), vec![Action::ToggleFloatingPanes])
        ]
    );
}

#[test]
fn partial_modified_exit_cannot_be_removed_as_a_toggle() {
    let mut draft = RebindDraft::default();
    draft.refresh(
        &info(
            Locked,
            &[
                (Locked, "Alt Enter", vec![switch(Normal)]),
                (Normal, "Alt Enter", vec![switch(Locked)]),
            ],
        ),
        Some(ManagedOwnership {
            base: Locked,
            primary: FamilyOwnership::Selected {
                leader: Some(key("Alt Enter")),
                slots: [(Locked, ManagedKey::Leader), (Normal, ManagedKey::Leader)].into(),
            },
            secondary: FamilyOwnership::Unknown,
        }),
    );
    draft.begin_capture();
    assert_eq!(draft.key(key("F12")), Some(Intent::Captured));
    assert_eq!(
        plan(&draft),
        Err(binding_conflict(
            (Locked, key("Alt Enter")),
            BindingConflict::AmbiguousToggle,
        ))
    );
    assert!(draft.is_dirty());
}

#[test]
fn enabling_a_partial_toggle_rejects_modified_exit_keys() {
    let mut draft = RebindDraft::default();
    draft.refresh(
        &info(Locked, &[(Locked, "F10", vec![switch(Normal)])]),
        Some(ManagedOwnership {
            base: Locked,
            primary: FamilyOwnership::Selected {
                leader: None,
                slots: [(Normal, ManagedKey::Leader), (Locked, ManagedKey::Leader)].into(),
            },
            secondary: FamilyOwnership::Unknown,
        }),
    );

    for chord in ["Super Enter", "Super Esc"] {
        let chord = key(chord);
        draft.begin_capture();
        assert_eq!(draft.key(chord.clone()), Some(Intent::Captured));
        assert_eq!(
            plan(&draft),
            Err(binding_conflict(
                (Resize, chord),
                BindingConflict::ModifiedExitNeedsCompleteToggle,
            ))
        );
        assert!(draft.is_dirty());
    }
}

#[test]
fn enabling_an_inactive_selection_requires_a_locked_exit() {
    for (base, proposed) in [(Normal, "Alt g"), (Locked, "F10")] {
        let mut draft = RebindDraft::default();
        draft.refresh(
            &info(base, &[]),
            Some(ManagedOwnership {
                base,
                primary: FamilyOwnership::Selected {
                    leader: None,
                    slots: [(Normal, ManagedKey::Leader)].into(),
                },
                secondary: FamilyOwnership::Absent,
            }),
        );
        if base == Locked {
            draft.begin_capture();
            draft.key(key(proposed));
        } else {
            draft.toggle_modifier(ModifierField::Primary, Alt);
        }
        assert_eq!(
            plan(&draft),
            Err(binding_conflict(
                (Locked, key(proposed)),
                BindingConflict::LastLockedExit,
            )),
            "{base:?}",
        );
    }
}

#[test]
fn enabling_default_primary_with_unknown_secondary_keeps_select_excluded() {
    let mut draft = RebindDraft::default();
    draft.refresh(
        &info(Normal, &[(Normal, "Alt n", vec![NEW_PANE])]),
        Some(ManagedOwnership {
            base: Normal,
            primary: FamilyOwnership::Absent,
            secondary: FamilyOwnership::Unknown,
        }),
    );
    draft.toggle_modifier(ModifierField::Primary, Super);
    let lock_and_quit: Vec<_> = plan(&draft)
        .unwrap()
        .keys_to_rebind
        .into_iter()
        .filter(|(mode, key, _)| {
            matches!(mode, Normal | Select) && matches!(key.bare_key, BareKey::Char('g' | 'q'))
        })
        .collect();
    assert_eq!(
        lock_and_quit,
        [
            (Normal, key("Super g"), vec![switch(Locked)]),
            (Normal, key("Super q"), vec![Action::Quit]),
        ],
    );
}

#[test]
fn suggested_unlock_keys_reach_a_legacy_terminal() {
    for chord in SUGGESTED_UNLOCK_KEYS {
        assert!(key(chord).legacy_terminal_can_send(), "{chord}");
    }
}

#[test]
fn an_applied_plan_survives_the_update_queued_before_it() {
    let before = info(
        Normal,
        &[
            (Normal, "Alt n", vec![NEW_PANE]),
            (Normal, "Alt f", vec![Action::ToggleFloatingPanes]),
        ],
    );
    let after = info(
        Normal,
        &[
            (Normal, "Super n", vec![NEW_PANE]),
            (Normal, "Super f", vec![Action::ToggleFloatingPanes]),
        ],
    );
    let preset = ManagedOwnership::from_preset(Preset::Default, &Modifiers::new(), &[Alt].into());
    let mut draft = RebindDraft::default();
    draft.refresh(&before, Some(preset));
    to_super(&mut draft);
    let plan = draft.plan_live().unwrap();
    draft.adopt(&plan);
    let adopted = draft.record();

    let mut queued = before.clone();
    queued.mode = Pane;
    draft.refresh(&queued, None);
    assert_eq!(draft.record(), adopted);
    assert_eq!(draft.secondary(), Some(&[Super].into()));
    let expected = draft.expected().unwrap();
    assert_eq!(expected.mode, Pane);
    assert_eq!(expected.keybinds.len(), after.keybinds.len());
    for (key, _) in &expected.keybinds[0].1 {
        assert_eq!(key.key_modifiers, [Super].into());
    }
    draft.refresh(&after, None);
    assert_eq!(draft.record(), adopted);

    // Once the new bindings were seen, the old ones are a real change.
    draft.refresh(&before, None);
    assert!(draft.unconfirmed(ModifierField::Secondary));

    // A refused request means that the old bindings were real after all.
    draft.adopt(&plan);
    draft.refused();
    draft.refresh(&before, None);
    assert!(draft.unconfirmed(ModifierField::Secondary));
}
