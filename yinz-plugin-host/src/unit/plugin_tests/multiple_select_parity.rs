//! Replay the original multiple-select recordings against the Rust plugin.
use super::runtime_parity::{assert_same_cells, cells, default_reply, WasmReference};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use yinz_builtins::multiple_select::MultipleSelect;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    ui::{serialize_ribbon_with_coordinates, serialize_text_with_coordinates, Text},
    v1, Actor, TypedReply,
};
use yinz_types::{
    data::{Event, ModeInfo, PaneInfo, PaneManifest, PluginCommand, TabInfo},
    input::actions::Action,
    internal_ids::{ClientId, PluginId, TabPosition, TerminalId},
    pane_id::PaneId,
    position::{ColumnCount, RowCount},
    units::FractionalSeconds,
};

const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};

struct Replay {
    recording: WasmReference,
    plugin: Harness<MultipleSelect>,
    mode: ModeInfo,
    selected: usize,
    /// Renders where the recording wrapped text that the plugin now clips.
    clipped: usize,
    _root: tempfile::TempDir,
}

impl Replay {
    fn new() -> (Self, Arc<AtomicU64>) {
        let clock = Arc::new(AtomicU64::new(1_000));
        let root = tempfile::tempdir().unwrap();
        let recording = WasmReference::new(
            "multiple-select",
            BTreeMap::new(),
            root.path(),
            Arc::new(default_reply),
        );
        let (start, time) = (Instant::now(), clock.clone());
        let plugin = MultipleSelect::with_clock(move || {
            start + Duration::from_millis(time.load(Ordering::SeqCst))
        });
        let mut replay = Self {
            recording,
            plugin: Harness::start(plugin, parent()).unwrap(),
            mode: ModeInfo::default(),
            selected: 0,
            clipped: 0,
            _root: root,
        };
        replay.expect_recorded_commands();
        replay.plugin.load(CLIENT, BTreeMap::new(), false).unwrap();
        replay.plugin.verify().unwrap();
        (replay, clock)
    }

    /// Script the recorded step's commands, in order, as the only ones the plugin may send.
    fn expect_recorded_commands(&mut self) -> Vec<Value> {
        let mut commands = self.recording.take_commands();
        // The SDK supplies these values at initialization.
        commands.retain(|command| command != "GetPluginIds");
        for command in &commands {
            // The native overlay releases input before the recorded close.
            if command == "CloseSelf" {
                self.plugin
                    .expect(
                        PluginCommand::ClearKeyPressesIntercepts,
                        TypedReply::Unit(()),
                    )
                    .unwrap();
            }
            if command.get("Subscribe").is_some() {
                let subscribe: PluginCommand = serde_json::from_value(command.clone()).unwrap();
                self.plugin.expect(subscribe, TypedReply::Unit(())).unwrap();
            } else {
                self.plugin.expect_raw(command.clone(), Ok(Value::Null));
            }
        }
        commands
    }

    fn event(&mut self, event: Event) -> Vec<Value> {
        match &event {
            Event::ModeUpdate(mode) => self.mode = mode.clone(),
            Event::PaneUpdate(manifest) => {
                self.selected = manifest
                    .panes
                    .values()
                    .flatten()
                    .filter(|pane| pane.index_in_pane_group.contains_key(&ClientId::new(1)))
                    .count();
            },
            _ => {},
        }
        let redraw = self.recording.update(&event);
        let commands = self.expect_recorded_commands();
        let done = self.plugin.update(CLIENT, event.clone()).unwrap();
        assert_eq!(
            done.render_requested, redraw,
            "update decision for {event:?}"
        );
        self.plugin.verify().unwrap();
        commands
    }

    fn render(&mut self, rows: usize, cols: usize) {
        let recorded = self.recording.render(rows, cols);
        self.expect_recorded_commands();
        let done = self.plugin.render(CLIENT, rows, cols).unwrap();
        self.plugin.verify().unwrap();
        let Ok(v1::Value::Frame(frame)) = done.value else {
            panic!("missing frame: {done:?}")
        };
        let cells = |frame: &str| cells(frame, rows, cols, &self.mode);
        let mut expected = cells(&recorded);
        let actual = cells(&frame);
        let blank = cells("");
        let bindings = !self.mode.keybinds.is_empty();
        match (self.selected, bindings, rows, cols) {
            (0, _, 6, 20) => {
                let wrapped: String = expected[4].iter().map(|cell| cell.character).collect();
                assert_eq!(wrapped.trim_end(), "THER CLIENT");
                expected[4] = blank[4].clone();
                self.clipped += 1;
            },
            (1.., true, 12, 34) => {
                let controls = cells(&clipped_controls(&self.mode));
                expected[9] = controls[9].clone();
                expected[10] = blank[10].clone();
                self.clipped += 1;
            },
            (1.., _, 6, 20) => {
                // The recording scrolled, so none of its rows line up.
                expected = cells(&clipped_group());
                self.clipped += 1;
            },
            _ => {},
        }
        assert_same_cells(&expected, &actual, &format!("{rows}x{cols}"));
    }

    fn viewports(&mut self) {
        for (rows, cols) in [(30, 120), (30, 100), (20, 60), (12, 34), (6, 20)] {
            self.render(rows, cols);
        }
    }
}

fn text(text: Text, y: usize) -> String {
    serialize_text_with_coordinates(&text, 0, y, None, None)
}

/// Row 9 at 34 columns, with Follow Focus cut at the pane's edge.
fn clipped_controls(mode: &ModeInfo) -> String {
    let ribbon = |label: Text, x| serialize_ribbon_with_coordinates(&label, x, 9, None, None);
    if mode.keybinds[0].1[0].0 == "Ctrl Left".parse().unwrap() {
        // The gap between the ribbons comes from the arrow's byte length.
        return ribbon(Text::new("<Ctrl ←> Toggle").color_range(0, 1..7), 0)
            + &ribbon(Text::new("<Alt 雪> ").color_range(0, 1..6).selected(), 21);
    }
    let mut follow = Text::new("<y> F").color_range(0, 1..2);
    if mode.currently_marking_pane_group == Some(true) {
        follow = follow.selected();
    }
    text(Text::new("Ctrl Alt + ").color_all(0), 9)
        + &ribbon(Text::new("<x> Toggle").color_range(0, 1..2), 11)
        + &ribbon(follow, 25)
}

/// The group view at 20 columns by 6 rows. The controls belong on row 7 and do not fit.
fn clipped_group() -> String {
    let keys = |line: &str, first: std::ops::Range<usize>, second: std::ops::Range<usize>| {
        Text::new(line).color_range(3, first).color_range(3, second)
    };
    text(keys("<ESC> - cancel, <TAB", 0..5, 16..20), 0)
        + &text(Text::new("GROUP ACTIONS (1 SEL").color_all(2), 2)
        + &text(keys("<b> - break out, <s>", 0..3, 17..20), 3)
        + &text(keys("<l> - break left, <r", 0..3, 18..20), 4)
        + &text(keys("<e> - embed, <f> - f", 0..3, 13..16), 5)
}

fn panes(count: usize, other_client: bool, own_tab: usize, tabs: usize) -> Event {
    let mut panes = vec![PaneInfo {
        id: PaneId::Plugin(PluginId::new(1)),
        ..Default::default()
    }];
    for index in 0..count {
        let mut groups = BTreeMap::from([(ClientId::new(1), count - index - 1)]);
        if other_client {
            groups.insert(ClientId::new(2), index);
        }
        panes.push(PaneInfo {
            id: PaneId::Terminal(TerminalId::new(index as u32 + 10)),
            index_in_pane_group: groups,
            ..Default::default()
        });
    }
    if other_client {
        panes.push(PaneInfo {
            id: PaneId::Plugin(PluginId::new(8)),
            index_in_pane_group: BTreeMap::from([(ClientId::new(2), count)]),
            ..Default::default()
        });
    }
    let mut manifest = PaneManifest::default();
    for tab in 0..tabs {
        manifest.panes.insert(TabPosition::new(tab), vec![]);
    }
    manifest.panes.insert(TabPosition::new(own_tab), panes);
    Event::PaneUpdate(manifest)
}
fn press(replay: &mut Replay, key: &str) -> Vec<Value> {
    replay.event(Event::InterceptedKeyPress(key.parse().unwrap()))
}

#[test]
fn multiple_select_rust_plugin_matches_recorded_group_actions_and_closing() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "multiple_select_actual_wasm_and_steel_match_group_actions_and_closing",
    );
    for key in ["b", "s", "f", "e", "c", "Esc"] {
        let (mut replay, _) = Replay::new();
        replay.event(panes(3, true, 1, 3));
        replay.render(16, 90);
        let commands = press(&mut replay, key);
        assert!(
            commands.contains(&json!("CloseSelf")),
            "{key}: {commands:?}"
        );
        assert!(replay.event(panes(2, false, 1, 3)).is_empty());
        assert!(press(&mut replay, "b").is_empty());
    }
    for (tab, tabs) in [(0, 1), (0, 3), (1, 3), (2, 3)] {
        for key in ["l", "r"] {
            let (mut replay, _) = Replay::new();
            replay.event(panes(2, true, tab, tabs));
            assert!(press(&mut replay, key).contains(&json!("CloseSelf")));
        }
    }
    let (mut replay, _) = Replay::new();
    press(&mut replay, "l");
    press(&mut replay, "r");
    replay.event(panes(0, false, 0, 1));
    assert!(press(&mut replay, "Tab").is_empty());
}

#[test]
fn multiple_select_rust_plugin_matches_recorded_viewports_bindings_and_coordinates() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "multiple_select_actual_wasm_and_steel_match_viewports_bindings_and_coordinates",
    );
    let (mut replay, _) = Replay::new();
    replay.viewports();
    replay.event(panes(0, true, 0, 1));
    replay.viewports();
    replay.event(panes(1, true, 0, 1));
    replay.viewports();
    let mut mode = ModeInfo::default();
    mode.keybinds = vec![(
        mode.mode,
        vec![
            (
                "Ctrl Alt x".parse().unwrap(),
                vec![Action::TogglePaneInGroup, Action::Quit],
            ),
            (
                "Ctrl Alt y".parse().unwrap(),
                vec![Action::ToggleGroupMarking],
            ),
        ],
    )];
    for following in [false, true] {
        mode.currently_marking_pane_group = Some(following);
        replay.event(Event::ModeUpdate(mode.clone()));
        replay.viewports();
        replay.event(Event::ModeUpdate(mode.clone()));
    }
    mode.keybinds[0].1[0].0 = "Ctrl Left".parse().unwrap();
    mode.keybinds[0].1[1].0 = "Alt 雪".parse().unwrap();
    replay.event(Event::ModeUpdate(mode));
    replay.viewports();
    for key in ["Ctrl b", "Alt s", "Shift Tab", "x"] {
        press(&mut replay, key);
    }
    replay.event(Event::Key("b".parse().unwrap())); // Only intercepted keys perform actions.
    for (rows, cols) in [(60, 240), (10, 30)] {
        replay.event(Event::TabUpdate(vec![TabInfo {
            active: true,
            display_area_rows: RowCount::new(rows),
            display_area_columns: ColumnCount::new(cols),
            ..Default::default()
        }]));
        press(&mut replay, "Tab");
        press(&mut replay, "Tab");
    }
    assert_eq!(
        replay.clipped, 9,
        "only the recordings that wrapped may differ from the plugin"
    );
}

#[test]
fn multiple_select_rust_plugin_matches_recorded_highlight_deadlines() {
    let _reference_trace = super::reference_trace::Scenario::new(
        "multiple_select_actual_wasm_and_steel_match_highlight_deadlines",
    );
    let (mut replay, clock) = Replay::new();
    replay.event(Event::Timer(FractionalSeconds::new(0.4)));
    replay.event(panes(1, true, 0, 1));
    let commands = replay.event(panes(2, true, 0, 1));
    assert!(commands.contains(&json!({"SetTimeout": 0.4})));
    clock.store(1_399, Ordering::SeqCst);
    replay.event(Event::Timer(FractionalSeconds::new(0.4)));
    let commands = replay.event(panes(3, true, 0, 1));
    assert!(!commands
        .iter()
        .any(|command| command.get("SetTimeout").is_some()));
    clock.store(1_400, Ordering::SeqCst);
    replay.event(Event::Timer(FractionalSeconds::new(0.4)));
    let commands = replay.event(panes(2, true, 0, 1));
    assert!(commands.contains(&json!({"SetTimeout": 0.4})));
    clock.store(1_800, Ordering::SeqCst);
    replay.event(Event::Timer(FractionalSeconds::new(0.4)));
    replay.event(panes(0, true, 0, 1));
    replay.render(18, 90);
}
