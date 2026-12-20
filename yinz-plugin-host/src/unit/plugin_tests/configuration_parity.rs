//! Replay the original Configuration recordings against the Rust pane.
use super::{
    reference_trace::{legacy_preset, Scenario},
    runtime_parity::{cells, default_reply, recorded_mode, WasmReference},
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use yinz_builtins::{
    configuration::Configuration,
    configuration_presets::{generate, Preset},
    configuration_rebind::{ModifierField, RebindDraft, RebindPlan},
};
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    v1, Actor, TypedReply,
};
use yinz_terminal::panes::terminal_character::{AnsiCode, TerminalCharacter};
use yinz_types::{
    data::{Event, KeyModifier, ModeInfo, PluginCommand, RebindOutcome},
    input::actions::Action,
};

const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};
const SIZES: [(usize, usize); 5] = [(120, 30), (100, 30), (60, 20), (34, 12), (20, 6)];
/// The rows of one size, by columns, that differ from a recording.
type Changed<'a> = &'a [(usize, &'a [usize])];
/// The original wrapped help and messages at the edge of the pane, and scrolled. The pane has
/// shorter help, and wraps a message in the rows that it needs. It also keeps the right edge of
/// the second menu item at 34 columns.
const NARROW: Changed = &[(34, &[0, 11]), (20, &[5])];
/// Besides, the original cut the modifier names to the width of a short leader above them.
const MODIFIERS: Changed = &[
    (60, &[11, 12, 13, 14]),
    (34, &[0, 7, 8, 9, 10, 11]),
    (20, &[5]),
];

struct Replay {
    recording: WasmReference,
    pane: Harness<Configuration>,
    mode: ModeInfo,
    _root: tempfile::TempDir,
}

impl Replay {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let host = Arc::new(default_reply);
        let recording =
            WasmReference::new("configuration", BTreeMap::new(), root.path(), host.clone());
        let mut pane = Harness::start(Configuration::default(), parent()).unwrap();
        for command in recording.take_commands() {
            if command == "GetPluginIds" {
                let ids = host(&PluginCommand::GetPluginIds).unwrap().unwrap();
                pane.expect_raw(command, Ok(ids.expect_json().clone()));
            } else {
                let command = serde_json::from_value(command).unwrap();
                pane.expect(command, TypedReply::Unit(())).unwrap();
            }
        }
        pane.load(CLIENT, BTreeMap::new(), false).unwrap();
        pane.verify().unwrap();
        Self {
            recording,
            pane,
            mode: ModeInfo::default(),
            _root: root,
        }
    }

    /// Deliver the recorded event to the pane, which must decide the same about a redraw.
    /// Returns the commands that the original sent.
    fn event(&mut self, event: Event) -> Vec<Value> {
        let redraw = self.recording.update(&event);
        assert_eq!(self.deliver(event.clone()), redraw, "{event:?}");
        self.recording.take_commands()
    }

    fn deliver(&mut self, mut event: Event) -> bool {
        if let Event::ModeUpdate(mode) = &mut event {
            // The recordings predate this capability. Without it the pane refuses leaders that
            // a legacy keyboard cannot send, which its own tests cover.
            mode.capabilities.kitty_keyboard = Some(true);
            self.mode = mode.clone();
        }
        let done = self.pane.update(CLIENT, event).unwrap();
        self.pane.verify().unwrap();
        done.render_requested
    }

    fn keys(&mut self, keys: &[&str]) {
        for key in keys {
            let commands = self.event(Event::Key(key.parse().unwrap()));
            assert!(commands.is_empty(), "{key}: {commands:?}");
        }
    }

    /// Keys that only the pane needs: the original edited leaders without asking about them.
    fn pane_keys(&mut self, keys: &[&str]) {
        for key in keys {
            self.deliver(Event::Key(key.parse().unwrap()));
            self.pane_text();
        }
    }

    /// Press a key that applied recorded leaders, with the request that the pane now sends.
    fn apply(
        &mut self,
        key: &str,
        save: bool,
        draft: &RebindDraft,
        outcome: RebindOutcome,
    ) -> (RebindPlan, Value) {
        let plan = draft.plan_live().unwrap();
        let command = PluginCommand::RebindKeysGuarded {
            keys_to_rebind: plan.edits.keys_to_rebind.clone(),
            keys_to_unbind: plan.edits.keys_to_unbind.clone(),
            write_config_to_disk: save,
            expected: Box::new(draft.expected().unwrap()),
        };
        self.pane
            .expect(command, TypedReply::Rebind(outcome))
            .unwrap();
        let mut commands = self.event(Event::Key(key.parse().unwrap()));
        let recorded = commands.pop().unwrap()["RebindKeys"].take();
        assert!(commands.is_empty(), "{commands:?}");
        assert_eq!(recorded["write_config_to_disk"], json!(save));
        (plan, recorded)
    }

    /// Press a key that applied a recorded preset, which the pane must send unchanged.
    fn apply_preset(&mut self, key: &str, source: &str, save: bool) {
        let recorded = self.recording.update(&Event::Key(key.parse().unwrap()));
        assert!(recorded);
        let commands = self.recording.take_commands();
        let [reconfigure, switch] = commands.as_slice() else {
            panic!("{commands:?}")
        };
        assert_eq!(
            *reconfigure,
            json!({"Reconfigure": [legacy_preset(source), save]})
        );
        let command = PluginCommand::Reconfigure(source.into(), save);
        self.pane.expect(command, TypedReply::Unit(())).unwrap();
        self.pane
            .expect(
                serde_json::from_value(switch.clone()).unwrap(),
                TypedReply::Unit(()),
            )
            .unwrap();
        assert!(self.deliver(Event::Key(key.parse().unwrap())));
    }

    fn frame(&mut self, rows: usize, columns: usize) -> String {
        let done = self.pane.render(CLIENT, rows, columns).unwrap();
        self.pane.verify().unwrap();
        let Ok(v1::Value::Frame(frame)) = done.value else {
            panic!("missing frame: {done:?}")
        };
        frame
    }

    fn pane_text(&mut self) -> String {
        let frame = self.frame(30, 100);
        let lines = cells(&frame, 30, 100, &self.mode);
        lines.iter().map(|line| text(line) + "\n").collect()
    }

    /// Compare every recorded size. Exactly the `changed` rows, by columns, may differ.
    fn viewports(&mut self, changed: Changed) {
        let mut found = Vec::new();
        let mut report = String::new();
        for (columns, rows) in SIZES {
            let recorded = self.recording.render(rows, columns);
            // The original wrapped and scrolled a line that did not fit. The pane clips it.
            let recorded = cells(&recorded, rows, columns + 200, &self.mode);
            let actual = self.frame(rows, columns);
            let actual = cells(&actual, rows, columns, &self.mode);
            let mut differ = Vec::new();
            for (row, (recorded, actual)) in recorded.iter().zip(&actual).enumerate() {
                let recorded = &recorded[..columns.min(recorded.len())];
                if visible(recorded) != visible(actual) {
                    differ.push(row);
                    let (recorded, actual) = (text(recorded), text(actual));
                    report += &format!("{columns}x{rows} row {row}\n-{recorded}\n+{actual}\n");
                }
            }
            if !differ.is_empty() {
                found.push((columns, differ));
            }
        }
        let changed: Vec<_> = changed
            .iter()
            .map(|(columns, rows)| (*columns, rows.to_vec()))
            .collect();
        assert_eq!(found, changed, "\n{report}");
    }
}

fn text(line: &[TerminalCharacter]) -> String {
    let line: String = line.iter().map(|cell| cell.character).collect();
    line.trim_end().into()
}

/// What can be seen of a line: the color of a blank's text cannot.
fn visible(line: &[TerminalCharacter]) -> Vec<String> {
    let mut line: Vec<_> = line
        .iter()
        .map(|cell| {
            let background = cell
                .styles
                .background
                .filter(|code| *code != AnsiCode::Reset);
            if cell.character == ' ' {
                format!("{background:?}")
            } else {
                format!("{} {:?}", cell.character, cell.styles)
            }
        })
        .collect();
    while line.last().is_some_and(|cell| cell == "None") {
        line.pop();
    }
    line
}

type Bindings = BTreeMap<String, Value>;

fn slot(mode: &Value, key: &Value) -> String {
    format!("{mode} {key}")
}

fn bindings(list: &Value) -> Bindings {
    list.as_array()
        .unwrap()
        .iter()
        .map(|binding| {
            let actions = binding.get(2).cloned().unwrap_or_default();
            (slot(&binding[0], &binding[1]), actions)
        })
        .collect()
}

/// The editor's own model of what the pane does, from the same public functions.
fn draft(mode: &ModeInfo, confirm: &[ModifierField]) -> RebindDraft {
    let mut draft = RebindDraft::default();
    draft.refresh(mode, None);
    draft.recognize(&[]);
    for field in [ModifierField::Primary, ModifierField::Secondary] {
        assert_eq!(draft.unconfirmed(field), confirm.contains(&field));
        if draft.unconfirmed(field) {
            let choice = draft.choices(field)[0].clone();
            draft.confirm(field, &choice);
        }
    }
    draft
}

#[test]
fn configuration_rust_pane_matches_recorded_leader_edits() {
    let _scenario =
        Scenario::new("actual_wasm_and_steel_configuration_leader_edits_and_unlock_capture");
    let mut replay = Replay::new();
    replay.event(Event::ModeUpdate(recorded_mode(false)));
    // The recorded keymap predates the notification shortcuts, so it matches no preset.
    let text = replay.pane_text();
    assert!(text.contains("Secondary: Alt n"), "{text}");
    assert!(text.contains("Needs confirming"), "{text}");
    replay.pane_keys(&["Down", "Right", "Space", "Enter", "Ctrl c"]);
    replay.viewports(MODIFIERS);
    replay.keys(&["Down", "Space", "Down", "Down", "Space"]);
    replay.viewports(&[
        (60, &[11, 12, 13, 14]),
        (34, &[0, 7, 8, 9, 10, 11]),
        (20, &[4, 5]),
    ]);

    let mut edited = draft(&replay.mode, &[ModifierField::Secondary]);
    edited.toggle_modifier(ModifierField::Primary, KeyModifier::Ctrl);
    edited.toggle_modifier(ModifierField::Primary, KeyModifier::Super);
    let (plan, recorded) = replay.apply("Enter", false, &edited, RebindOutcome::Applied);
    compare_leader_change(&replay.mode, &plan, &recorded);
    // The original went back to the old leader until the next update. The pane shows the live one.
    replay.viewports(&[
        (120, &[15, 16, 18]),
        (100, &[15, 16, 18]),
        (60, &[10, 11, 12, 13, 14]),
        (34, &[0, 6, 7, 8, 9, 10, 11]),
        (20, &[3, 4, 5]),
    ]);
    replay.keys(&["Esc"]);

    // The original showed this keymap's base mode as Locked with the same bindings.
    replay.event(Event::ModeUpdate(recorded_mode(true)));
    replay.pane_keys(&[
        "Down", "Space", "Enter", "Right", "Space", "Enter", "Ctrl c",
    ]);
    replay.viewports(MODIFIERS);
    replay.keys(&["Down", "Space"]);
    replay.viewports(&[
        (120, &[29]),
        (100, &[29]),
        (60, &[11, 12, 13, 14, 15, 19]),
        (34, &[0, 7, 8, 9, 10, 11]),
        (20, &[5]),
    ]);
    replay.keys(&["Alt Esc"]);
    // The toggle is missing in Select mode, where Alt Esc could then not be told from Esc. The
    // original bound it in every mode, and the pane changes nothing.
    let commands = replay.event(Event::Key("Ctrl a".parse().unwrap()));
    assert_eq!(commands.len(), 1);
    assert_eq!(
        commands[0]["RebindKeys"]["write_config_to_disk"],
        json!(true)
    );
    let text = replay.pane_text();
    assert!(
        text.contains("Nothing changed. Ctrl g is not the toggle in Select mode"),
        "{text}"
    );
    replay.viewports(&[
        (120, &[15, 21, 22]),
        (100, &[15, 21, 22]),
        (60, &[10, 11, 12, 13, 14, 16, 17, 18]),
        (34, &[0, 6, 7, 8, 9, 10, 11]),
        (20, &[0, 1, 2, 3, 4, 5]),
    ]);
}

/// The original bound every generated shortcut again. The pane moves the ones that are live.
fn compare_leader_change(mode: &ModeInfo, plan: &RebindPlan, recorded: &Value) {
    let live: Bindings = mode
        .keybinds
        .iter()
        .flat_map(|(mode, bindings)| {
            bindings
                .iter()
                .map(move |(key, actions)| (slot(&json!(mode), &json!(key)), json!(actions)))
        })
        .collect();
    let mode_of = |slot: &str| slot.split(' ').next().unwrap().trim_matches('"').to_owned();
    let moved = bindings(&json!(plan.edits.keys_to_rebind));
    let recorded = bindings(&recorded["keys_to_rebind"]);
    let mut modes = BTreeSet::new();
    for (slot, actions) in &moved {
        match recorded.get(slot) {
            // The original replaced the action that this keymap has in Search mode.
            Some(_) if slot.starts_with(r#""Search" {"bare_key":{"Char":"s"}"#) => {
                assert_eq!(*actions, json!([{"SwitchToMode":{"input_mode":"Normal"}}]));
            },
            Some(recorded) => assert_eq!(actions, recorded, "{slot}"),
            None => {
                modes.insert(mode_of(slot));
            },
        }
    }
    // The original left these modes on the old leader.
    let left = ["EnterSearch", "Prompt", "RenamePane", "RenameTab", "Tmux"];
    assert_eq!(modes, left.map(str::to_owned).into());
    // Its other requests repeated a live binding, or added one that this keymap does not have.
    let mut added = BTreeSet::new();
    for (slot, actions) in recorded
        .iter()
        .filter(|(slot, _)| !moved.contains_key(*slot))
    {
        match live.get(slot) {
            Some(live) => assert_eq!(actions, live, "{slot}"),
            None if *actions == json!([Action::ActivateLastNotification]) => {
                added.insert("notification".to_owned());
            },
            None => {
                added.insert(mode_of(slot));
            },
        }
    }
    assert_eq!(
        added,
        ["Locked", "Select", "notification"]
            .map(str::to_owned)
            .into()
    );
    for (mode, key) in &plan.edits.keys_to_unbind {
        assert!(
            live.contains_key(&slot(&json!(mode), &json!(key))),
            "{mode:?} {key}"
        );
    }
}

#[test]
fn configuration_rust_pane_matches_recorded_presets() {
    let _scenario = Scenario::new("actual_wasm_and_steel_configuration_presets_and_setup_wizard");
    let mut replay = Replay::new();
    replay.event(Event::ModeUpdate(recorded_mode(false)));
    replay.keys(&["Tab"]);
    replay.viewports(NARROW);
    replay.keys(&["Down"]);
    let [default, unlock_first] = [Preset::Default, Preset::UnlockFirst].map(|preset| {
        generate(
            preset,
            &[KeyModifier::Ctrl].into(),
            &[KeyModifier::Alt].into(),
        )
    });
    replay.apply_preset("Enter", &default, false);
    replay.viewports(&[(34, &[0, 10, 11]), (20, &[3, 4, 5])]);
    replay.keys(&["Esc", "Down", "Down"]);
    replay.apply_preset("Ctrl a", &unlock_first, true);
    // The recorded first run had one step. The setup tests of the pane cover its three steps.
}

#[test]
fn configuration_rust_pane_matches_recorded_notifications() {
    let _scenario =
        Scenario::new("actual_wasm_and_steel_configuration_notifications_and_custom_bindings");
    let mut replay = Replay::new();
    replay.event(Event::ModeUpdate(recorded_mode(false)));
    let mut custom = recorded_mode(false);
    let modifiers = [KeyModifier::Super, KeyModifier::Shift];
    for (_, bindings) in &mut custom.keybinds {
        for (key, _) in bindings {
            if !key.key_modifiers.is_empty() {
                key.key_modifiers = modifiers.into();
            }
        }
    }
    replay.event(Event::ModeUpdate(custom.clone()));
    // Many shortcuts now share each chord, so the pane asks what the secondary leader manages.
    replay.viewports(&[
        (120, &[15, 16, 17, 18, 19]),
        (100, &[15, 16, 17, 18, 19]),
        (60, &[10, 11, 12, 13, 14]),
        (34, &[0, 6, 7, 8, 9, 10, 11]),
        (20, &[4, 5]),
    ]);
    custom.keybinds.clear();
    // The original kept showing the leaders of the previous keymap. There are none.
    const UNBOUND: Changed = &[
        (120, &[15, 18, 19, 21]),
        (100, &[15, 18, 19, 21]),
        (60, &[10, 13, 14, 16, 17]),
        (34, &[0, 6, 9, 10, 11]),
        (20, &[4, 5]),
    ];
    replay.event(Event::ModeUpdate(custom));
    replay.viewports(UNBOUND);
    replay.event(Event::FailedToWriteConfigToDisk {
        file_path: Some("/tmp/config.kdl".into()),
        reason: Some("read only".into()),
    });
    replay.viewports(&[
        (120, &[15, 18, 19]),
        (100, &[15, 18, 19]),
        (60, &[10, 13, 14, 16, 17]),
        (34, &[0, 6, 9, 10, 11]),
        (20, &[2, 3, 4, 5]),
    ]);
    replay.keys(&["Down"]);
    replay.viewports(UNBOUND);
    // The original bound every shortcut of those leaders again. Nothing was edited here.
    let empty = draft(&replay.mode, &[]);
    let (plan, _) = replay.apply("Enter", false, &empty, RebindOutcome::Applied);
    assert!(plan.edits.keys_to_rebind.is_empty() && plan.edits.keys_to_unbind.is_empty());
}
