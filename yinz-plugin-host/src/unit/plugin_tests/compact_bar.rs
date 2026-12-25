use super::{
    bar_parity::{rgb_theme, shipped, NOW},
    reference_trace::Trace,
};
use serde_json::{json, Value};
use strum::IntoEnumIterator;
use yinz_builtins::compact_bar::{render_bar, CompactBar, Region, Target, TooltipLayout};
use yinz_terminal::panes::{grid::Grid, terminal_character::TerminalCharacter};
use yinz_types::data::Event;
use yinz_types::{
    data::{
        ClientId, CopyDestination, InputMode, ModeInfo, Mouse, PaneId, PaneInfo, PaneInfoGeometry,
        PaneInfoProcess, PaneInfoRect, PaneManifest, PipeMessage, PipeSource, TabInfo,
    },
    geometry::Direction,
    input::{
        actions::{Action, RunCommandAction},
        layout::{PluginAlias, RunPluginOrAlias},
    },
    internal_ids::{PluginId, TabId, TabPosition},
    keys::{BareKey, KeyWithModifier},
    position::{Column, ColumnCount, RowCount},
};

use yinz_plugin_sdk::{
    testing::{parent, Harness},
    v1, Actor, PluginCommand,
};

const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};

fn sdk(config: &[(&str, &str)], hostname: &str, client: u32) -> Harness<CompactBar> {
    let mut bar = Harness::start(CompactBar::default(), parent()).unwrap();
    respond_as(&mut bar, hostname, client);
    assert!(
        bar.load(
            CLIENT,
            config
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            false
        )
        .unwrap()
        .loaded
    );
    bar
}

fn respond_as(bar: &mut Harness<CompactBar>, hostname: &str, client: u32) {
    let ids = json!({"plugin_id":0,"yinz_pid":1,"initial_cwd":"/","client_id":client,"hostname":hostname,"host_id":"test"});
    bar.respond_with(move |cmd| {
        Ok(if matches!(cmd, PluginCommand::GetPluginIds) {
            ids.clone()
        } else {
            Value::Null
        })
    });
}

fn frame(bar: &mut Harness<CompactBar>, rows: usize, cols: usize) -> String {
    let Ok(v1::Value::Frame(output)) = bar.render(CLIENT, rows, cols).unwrap().value else {
        panic!("missing SDK frame")
    };
    output
}

struct Replay {
    trace: Trace,
    bar: Harness<CompactBar>,
    mode: ModeInfo,
    cursor: usize,
    regions: Vec<Region>,
    tabs: Vec<TabInfo>,
    hostname: String,
    tooltip: bool,
    key: Option<String>,
    selected: bool,
    feedback: bool,
    placement: Option<Value>,
}

fn replay(configuration: &[(&str, &str)], hostname: &str) -> Replay {
    let config: std::collections::BTreeMap<_, _> = configuration.iter().copied().collect();
    let cache = tempfile::tempdir().unwrap();
    let mut replay = Replay {
        trace: Trace::new(
            "bars",
            "compact-bar",
            json!([config, hostname]),
            cache.path(),
        ),
        bar: sdk(configuration, hostname, 0),
        mode: ModeInfo::default(),
        cursor: 0,
        regions: vec![],
        tabs: vec![],
        hostname: hostname.into(),
        tooltip: config.get("is_tooltip") == Some(&"true"),
        key: config.get("tooltip").map(|s| s.to_string()),
        selected: false,
        feedback: false,
        placement: None,
    };
    replay.check(json!(["load"]), None);
    replay
}

impl Replay {
    fn check(&mut self, input: Value, commands: Option<Vec<Value>>) -> Value {
        let (result, _) = self.trace.replay(json!([input, NOW, 19800]), |_| {
            panic!("unexpected host call")
        });
        let normalize = |mut cmds: Vec<Value>| {
            for command in &mut cmds {
                if let Some(Value::Array(events)) = command.get_mut("Subscribe") {
                    events.sort_by_key(Value::to_string);
                }
            }
            cmds
        };
        let mut expected = normalize(serde_json::from_value(result["commands"].clone()).unwrap());
        let deno: Vec<(Value, u32)> =
            serde_json::from_value(result["deno_commands"].clone()).unwrap();
        assert_eq!(normalize(deno.into_iter().map(|c| c.0).collect()), expected);
        // Older traces only repositioned on mode updates. Reuse the last command
        // with the new layout dimensions when bindings arrive after placement.
        if input[1].get("InitialKeybinds").is_some()
            && let Some(command) = &self.placement
        {
            let coords = &command["ChangeFloatingPanesCoordinates"][0][1];
            let (rows, cols) = TooltipLayout::new(&self.mode).preferred_size();
            if coords["width"]["Fixed"] != cols + 4 || coords["height"]["Fixed"] != rows + 2 {
                expected.push(command.clone());
            }
        }
        // Current labels and grapheme widths change the preferred size in older recordings.
        for cmd in &mut expected {
            for path in [
                "/ChangeFloatingPanesCoordinates/0/1",
                "/MessageToPlugin/floating_pane_coordinates",
            ] {
                if let Some(coords) = cmd.pointer_mut(path) {
                    let (rows, cols) = TooltipLayout::new(&self.mode).preferred_size();
                    let height = self
                        .tabs
                        .iter()
                        .find(|t| t.active)
                        .map_or(0, |t| t.display_area_rows.get());
                    coords["width"]["Fixed"] = json!(cols + 4);
                    coords["height"]["Fixed"] = json!(rows + 2);
                    coords["y"]["Fixed"] = json!(height.saturating_sub(rows + 4));
                }
            }
        }
        if let Some(command) = expected
            .iter()
            .find(|c| c.get("ChangeFloatingPanesCoordinates").is_some())
        {
            self.placement = Some(command.clone());
        }
        let actual = normalize(
            self.bar.commands()[self.cursor..]
                .iter()
                .map(|c| c.call.command.clone())
                .collect(),
        );
        self.cursor = self.bar.commands().len();
        assert_eq!(actual, commands.unwrap_or(expected), "{:?}", self.mode.mode);
        if input[0] != "render" {
            assert_eq!(result["deno"], result["wasm"]);
        } else {
            let cells = |text: &str| {
                super::runtime_parity::cells(
                    text,
                    input[1].as_u64().unwrap() as usize,
                    input[2].as_u64().unwrap() as usize,
                    &self.mode,
                )
            };
            assert_eq!(
                cells(result["wasm"].as_str().unwrap()),
                cells(result["deno"].as_str().unwrap())
            );
        }
        result["wasm"].clone()
    }

    fn event(&mut self, event: Event) {
        let mut commands = None;
        match &event {
            Event::InitialKeybinds(keys) if !keys.is_empty() => self.mode.keybinds = keys.clone(),
            Event::ModeUpdate(mode) => {
                let mut next = mode.clone();
                if next.keybinds.is_empty() {
                    next.keybinds = self.mode.keybinds.clone();
                }
                self.mode = next;
            },
            Event::TabUpdate(tabs) if tabs.iter().any(|t| t.active) => self.tabs = tabs.clone(),
            Event::PaneUpdate(panes) => {
                self.selected = panes
                    .panes
                    .values()
                    .flatten()
                    .any(|p| p.geometry.outer.x != p.geometry.content.x)
            },
            Event::CopyToClipboard(_) | Event::SystemClipboardFailure => self.feedback = true,
            Event::InputReceived => self.feedback = false,
            Event::Mouse(Mouse::LeftClick(0, col)) => {
                commands = Some(
                    self.regions
                        .iter()
                        .filter(|r| r.columns.contains(col))
                        .filter_map(|r| match r.target {
                            Target::HostName => Some(json!({"RunAction": ["OpenSessions", {}]})),
                            Target::HostSession => Some(json!("FocusHostSession")),
                            Target::Connection => None,
                            Target::Tab(pos) => self
                                .tabs
                                .iter()
                                .any(|t| !t.active && t.position == pos)
                                .then(|| json!({"SwitchTabTo":pos.get()+1})),
                        })
                        .collect(),
                );
            },
            Event::Mouse(_) if self.tabs.is_empty() => commands = Some(vec![]),
            _ => {},
        }
        let input = json!(["update", event]);
        let done = self.bar.update(CLIENT, event).unwrap();
        assert_eq!(done.value, Ok(v1::Value::Unit));
        assert_eq!(json!(done.render_requested), self.check(input, commands));
    }

    fn pipe(&mut self, message: PipeMessage) {
        let input = json!(["pipe", message]);
        let done = self.bar.pipe(CLIENT, message).unwrap();
        assert_eq!(done.value, Ok(v1::Value::Unit));
        assert_eq!(json!(done.render_requested), self.check(input, None));
    }

    fn render(&mut self, rows: usize, cols: usize) -> String {
        let output = frame(&mut self.bar, rows, cols);
        let recorded = self.check(json!(["render", rows, cols]), None);
        self.regions.clear();
        if rows == 0 || cols == 0 {
            assert!(output.is_empty());
            return output;
        }
        let arrows = !self.mode.capabilities.arrow_fonts;
        let cells = compact_cells(&self.mode, arrows, rows, cols, &output);
        // These viewports fit the recorded rows without the new clipping or fallback layout.
        let table = matches!(
            self.mode.mode,
            InputMode::Pane
                | InputMode::Tab
                | InputMode::Scroll
                | InputMode::Resize
                | InputMode::Search
                | InputMode::Session
        );
        if self.tooltip && table && rows >= 24 && cols >= 120
            || self.feedback && cols >= 40
            || !self.tooltip && cols >= 120 && self.tabs.len() == 5
        {
            let original =
                super::runtime_parity::cells(recorded.as_str().unwrap(), rows, cols, &self.mode);
            let shown = super::runtime_parity::without_buttons(cells[..rows].to_vec());
            assert_eq!(shown, original, "{:?}", self.mode.mode);
        }
        if !self.tooltip && !self.feedback {
            let expected = render_bar(
                &self.mode,
                &self.tabs,
                &self.hostname,
                self.key.as_deref(),
                self.selected,
                cols,
            );
            assert_eq!(output, expected.output);
            self.regions = expected.regions;
        }
        if self.tooltip {
            assert_eq!(output, TooltipLayout::new(&self.mode).render(rows, cols));
        }
        compact_line(&cells[0])
    }
}

fn tabs(names: &[&str], active: usize) -> Vec<TabInfo> {
    names
        .iter()
        .enumerate()
        .map(|(position, name)| TabInfo {
            position: TabPosition::new(position),
            name: (*name).into(),
            active: position == active,
            display_area_rows: RowCount::new(30),
            display_area_columns: ColumnCount::new(120),
            ..Default::default()
        })
        .collect()
}

fn widths(pair: &mut Replay) {
    for cols in 0..=180 {
        pair.render(1, cols);
    }
    for rows in [0, 2] {
        pair.render(rows, 240);
    }
}

fn manifest(own_tab: usize, tooltip: bool) -> PaneManifest {
    PaneManifest {
        panes: [(
            TabPosition::new(own_tab),
            vec![
                PaneInfo {
                    id: PaneId::Plugin(PluginId::new(0)),
                    process: PaneInfoProcess {
                        plugin_url: Some("yinz:compact-bar".into()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                PaneInfo {
                    id: PaneId::Plugin(PluginId::new(1)),
                    geometry: PaneInfoGeometry {
                        content: PaneInfoRect {
                            x: Column::new(usize::from(tooltip)),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                    process: PaneInfoProcess {
                        plugin_url: Some("yinz:compact-bar".into()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ],
        )]
        .into_iter()
        .collect(),
    }
}

fn message(name: &str, private: bool, client: Option<&str>) -> PipeMessage {
    PipeMessage::new(
        PipeSource::Keybind,
        name,
        &client.map(str::to_owned),
        &None,
        private,
    )
}

#[test]
fn compact_bar_wasm_deno_titles_overflow_and_modes() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "compact_bar_wasm_deno_titles_overflow_and_modes",
    );
    let mut pair = replay(&[], "");
    assert!(pair.render(1, 80).trim().is_empty());
    let names = [
        "",
        "main",
        "a very long tab title that exceeds the forty column ceiling",
        "日本語の長いタイトル日本語の長いタイトル日本語の長いタイトル",
        "a\u{301}\u{301}bcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyz",
        "🦀👨‍👩‍👧‍👦workspace",
        "last",
    ];
    for simple in [false, true] {
        for mode in InputMode::iter() {
            let mut info = shipped(mode);
            info.capabilities.arrow_fonts = simple;
            pair.event(Event::ModeUpdate(info));
            for active in [0, 3, 6] {
                pair.event(Event::TabUpdate(tabs(&names, active)));
                if matches!(mode, InputMode::Normal | InputMode::RenameTab) {
                    widths(&mut pair);
                } else {
                    for cols in [0, 1, 15, 30, 60, 80, 120, 180, 240] {
                        pair.render(1, cols);
                    }
                }
            }
        }
    }
    for count in [12, 102, 10_002] {
        for active in [0, count - 1] {
            pair.event(Event::TabUpdate(tabs(&vec!["tab"; count], active)));
            pair.render(1, 80);
        }
    }
}

#[test]
fn compact_bar_wasm_deno_markers_nested_hints_and_themes() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "compact_bar_wasm_deno_markers_nested_hints_and_themes",
    );
    let mut pair = replay(&[("tooltip", "Ctrl t")], "host-日本");
    for simple in [false, true] {
        for dim in [0, 1, 2] {
            let mut info = shipped(InputMode::Normal);
            rgb_theme(&mut info);
            info.capabilities.arrow_fonts = simple;
            info.session_name = Some("work".into());
            info.session_dimmed = Some(dim == 1);
            info.session_ascended = Some(dim == 2);
            info.host_fullscreen = Some(dim == 2);
            info.session_ancestry = vec!["parent".into()];
            for bound in [false, true] {
                let keys = if bound {
                    vec![
                        KeyWithModifier::new(BareKey::Char('界')).with_alt_modifier(),
                        KeyWithModifier::new(BareKey::Left).with_ctrl_modifier(),
                    ]
                } else {
                    vec![]
                };
                info.nested_ascend_keys = keys.clone();
                info.nested_descend_keys = keys;
                pair.event(Event::ModeUpdate(info.clone()));
                for active in 0..4 {
                    let mut tabs = tabs(
                        &[
                            "one",
                            "two",
                            "three",
                            "a very long active tab title that is truncated",
                        ],
                        active,
                    );
                    for (index, tab) in tabs.iter_mut().enumerate() {
                        tab.is_fullscreen_active = index == 0;
                        tab.is_sync_panes_active = index <= 1;
                        tab.has_bell_notification = index % 2 == 0;
                        tab.is_flashing_bell = index == 3;
                        tab.other_focused_clients =
                            [0, 1, 2, 10, 11].into_iter().map(ClientId::new).collect();
                    }
                    pair.event(Event::TabUpdate(tabs));
                    pair.event(Event::PaneUpdate(manifest(active, bound)));
                    widths(&mut pair);
                }
            }
        }
    }
}

#[test]
fn compact_bar_wasm_deno_mouse_ranges_and_breadcrumbs() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "compact_bar_wasm_deno_mouse_ranges_and_breadcrumbs",
    );
    let mut pair = replay(&[], "host");
    for simple in [false, true] {
        for nested in [false, true] {
            for hide_name in [false, true] {
                let mut info = shipped(InputMode::Normal);
                info.capabilities.arrow_fonts = simple;
                info.session_name = Some("child".into());
                info.host_fullscreen = Some(nested);
                info.session_ancestry = vec!["root".into(), "parent-日本".into()];
                info.style.hide_session_name = hide_name;
                pair.event(Event::ModeUpdate(info));
                for active in [0, 2, 4] {
                    pair.event(Event::TabUpdate(tabs(
                        &["one", "two", "日本", "four", "five"],
                        active,
                    )));
                    for cols in [15, 30, 45, 60, 80, 120] {
                        pair.render(1, cols);
                        for col in 0..=cols + 1 {
                            pair.event(Event::Mouse(Mouse::Hover(0, col)));
                            pair.event(Event::Mouse(Mouse::LeftClick(0, col)));
                        }
                    }
                    for mouse in [
                        Mouse::ScrollUp(2),
                        Mouse::ScrollDown(2),
                        Mouse::RightClick(0, 10),
                        Mouse::Hold(0, 10),
                        Mouse::Release(0, 10),
                        Mouse::LeftClick(0, usize::MAX),
                    ] {
                        pair.event(Event::Mouse(mouse));
                    }
                }
            }
        }
    }
}

#[test]
fn compact_bar_wasm_deno_swap_layout_and_clipboard_lifetimes() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "compact_bar_wasm_deno_swap_layout_and_clipboard_lifetimes",
    );
    for tooltip in ["", "Ctrl t", "Alt 界"] {
        let mut pair = replay(&[("tooltip", tooltip)], "");
        for mode in [InputMode::Normal, InputMode::Locked, InputMode::RenameTab] {
            for simple in [false, true] {
                let mut info = shipped(mode);
                rgb_theme(&mut info);
                info.capabilities.arrow_fonts = simple;
                pair.event(Event::ModeUpdate(info));
                for dirty in [false, true] {
                    for layout in [None, Some("vertical"), Some("日本straße")] {
                        let mut tabs = tabs(&["main", "other"], 0);
                        tabs[0].active_swap_layout_name = layout.map(str::to_owned);
                        tabs[0].is_swap_layout_dirty = dirty;
                        pair.event(Event::TabUpdate(tabs));
                        for cols in [20, 40, 60, 80, 120] {
                            pair.render(1, cols);
                        }
                    }
                }
                for event in [
                    Event::CopyToClipboard(CopyDestination::System),
                    Event::CopyToClipboard(CopyDestination::System),
                    Event::SystemClipboardFailure,
                    Event::CopyToClipboard(CopyDestination::Primary),
                    Event::CopyToClipboard(CopyDestination::Command),
                    Event::InputReceived,
                    Event::InputReceived,
                    Event::SystemClipboardFailure,
                    Event::SystemClipboardFailure,
                    Event::InputReceived,
                ] {
                    pair.event(event);
                    for cols in [0, 1, 20, 40, 80] {
                        pair.render(1, cols);
                    }
                    pair.event(Event::Mouse(Mouse::LeftClick(0, 30)));
                }
            }
        }
    }
}

#[test]
fn compact_bar_wasm_deno_startup_duplicates_and_cached_keybinds() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "compact_bar_wasm_deno_startup_duplicates_and_cached_keybinds",
    );
    for configuration in [vec![], vec![("is_tooltip", "invalid")]] {
        let mut pair = replay(&configuration, "host");
        for event in [
            Event::ModeUpdate(ModeInfo::default()),
            Event::InitialKeybinds(vec![]),
            Event::TabUpdate(vec![]),
            Event::PaneUpdate(PaneManifest::default()),
            Event::Mouse(Mouse::ScrollUp(1)),
            Event::Mouse(Mouse::ScrollDown(1)),
            Event::InputReceived,
        ] {
            pair.event(event);
        }
        let tab_update = tabs(&["main"], 0);
        pair.event(Event::TabUpdate(tab_update.clone()));
        pair.event(Event::TabUpdate(tab_update));
        let mut info = shipped(InputMode::Normal);
        pair.event(Event::InitialKeybinds(info.keybinds.clone()));
        info.keybinds.clear();
        pair.event(Event::ModeUpdate(info.clone()));
        pair.event(Event::ModeUpdate(info));
        pair.event(Event::InitialKeybinds(vec![]));
        pair.event(Event::TabUpdate(vec![]));
        pair.event(Event::TabUpdate(tabs(&["inactive"], 1)));
        widths(&mut pair);
        pair.pipe(message("toggle_tooltip", true, Some("0")));
    }
}

#[test]
fn compact_bar_wasm_deno_tooltip_modes_and_dimensions() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "compact_bar_wasm_deno_tooltip_modes_and_dimensions",
    );
    let mut pair = replay(&[("is_tooltip", "true")], "host");
    // A persisted tooltip survives all mode transitions; commands still record repositioning.
    pair.pipe(message("toggle_persisted_tooltip", true, None));
    pair.event(Event::TabUpdate(tabs(&["main", "other"], 0)));
    for simple in [false, true] {
        for mode in InputMode::iter() {
            let mut info = shipped(mode);
            rgb_theme(&mut info);
            info.capabilities.arrow_fonts = simple;
            pair.event(Event::ModeUpdate(info.clone()));
            pair.event(Event::ModeUpdate(info));
            for rows in [0, 1, 3, 8, 24] {
                for cols in [0, 1, 10, 30, 60, 80, 120, 240] {
                    pair.render(rows, cols);
                }
            }
        }
    }
    pair.event(Event::InitialKeybinds(vec![]));
    pair.event(Event::ModeUpdate(ModeInfo::default()));
    pair.render(8, 120);
}

#[test]
fn compact_bar_wasm_deno_tooltip_grouped_custom_keys() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "compact_bar_wasm_deno_tooltip_grouped_custom_keys",
    );
    let mut pair = replay(&[("is_tooltip", "true")], "");
    pair.pipe(message("toggle_persisted_tooltip", true, None));
    for mode in [InputMode::Normal, InputMode::Pane, InputMode::Locked] {
        let action = if mode == InputMode::Pane {
            Action::MoveFocus {
                direction: Direction::Left,
            }
        } else {
            Action::SwitchToMode {
                input_mode: if mode == InputMode::Normal {
                    InputMode::Locked
                } else {
                    InputMode::Normal
                },
            }
        };
        for keys in [
            vec![BareKey::Esc, BareKey::Enter],
            vec![BareKey::Char('界')],
            vec![
                BareKey::Esc,
                BareKey::Enter,
                BareKey::Char('l'),
                BareKey::Char('h'),
                BareKey::Char('h'),
                BareKey::Char('k'),
                BareKey::Char('j'),
                BareKey::Char('L'),
                BareKey::Char('H'),
                BareKey::Left,
                BareKey::Left,
                BareKey::Down,
                BareKey::Right,
                BareKey::Up,
                BareKey::Char(']'),
                BareKey::Char('['),
                BareKey::Char('='),
                BareKey::Char('-'),
                BareKey::Char('+'),
                BareKey::PageDown,
                BareKey::PageUp,
                BareKey::Char('界'),
            ],
        ] {
            let mut keybinds: Vec<_> = keys
                .into_iter()
                .map(|key| (KeyWithModifier::new(key), vec![action.clone()]))
                .collect();
            if keybinds.len() > 2 {
                keybinds.push((
                    KeyWithModifier::new(BareKey::Char('x')).with_alt_modifier(),
                    vec![action.clone()],
                ));
                keybinds.push((
                    KeyWithModifier::new(BareKey::Char('z')),
                    vec![Action::Quit, action.clone()],
                ));
            }
            pair.event(Event::InitialKeybinds(vec![(mode, keybinds)]));
            pair.event(Event::ModeUpdate(ModeInfo {
                mode,
                ..Default::default()
            }));
            for cols in [0, 1, 10, 30, 60, 80, 120, 240] {
                pair.render(8, cols);
            }
        }
    }
}

#[test]
fn compact_bar_wasm_deno_tooltip_action_wire_payloads() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "compact_bar_wasm_deno_tooltip_action_wire_payloads",
    );
    let mut pair = replay(&[("is_tooltip", "true")], "");
    pair.pipe(message("toggle_persisted_tooltip", true, None));
    // Wasm's action protobuf omits these pane/launch fields. Key hints must still match
    // the reference when Deno receives the richer native event.
    let launch = |extra_fields: bool, should_float| Action::LaunchPlugin {
        plugin: RunPluginOrAlias::Alias(PluginAlias::new(
            "agents",
            &None,
            extra_fields.then(|| "/tmp/alias".into()),
        )),
        should_float,
        should_open_in_place: false,
        close_replaced_pane: extra_fields,
        skip_cache: false,
        cwd: extra_fields.then(|| "/tmp/launch".into()),
        no_focus: extra_fields,
        tab_id: extra_fields.then(|| TabId::new(7)),
    };
    for (mode, bindings) in [
        (
            InputMode::Pane,
            vec![
                (
                    'n',
                    Action::NewPane {
                        direction: None,
                        pane_name: None,
                        start_suppressed: true,
                    },
                ),
                (
                    'r',
                    Action::NewPane {
                        direction: Some(Direction::Right),
                        pane_name: None,
                        start_suppressed: true,
                    },
                ),
                (
                    'd',
                    Action::NewPane {
                        direction: Some(Direction::Down),
                        pane_name: None,
                        start_suppressed: true,
                    },
                ),
                (
                    's',
                    Action::NewStackedPane {
                        command: Some(RunCommandAction {
                            command: "/usr/bin/true".into(),
                            ..Default::default()
                        }),
                        pane_name: Some("custom".into()),
                        near_current_pane: true,
                        no_focus: true,
                        tab_id: Some(TabId::new(7)),
                    },
                ),
            ],
        ),
        (
            InputMode::Agent,
            vec![
                ('a', launch(false, false)),
                ('b', launch(true, false)),
                ('c', launch(false, true)),
            ],
        ),
    ] {
        let keybinds = vec![(
            mode,
            bindings
                .into_iter()
                .map(|(key, action)| (KeyWithModifier::new(BareKey::Char(key)), vec![action]))
                .collect(),
        )];
        pair.event(Event::InitialKeybinds(keybinds));
        pair.event(Event::ModeUpdate(ModeInfo {
            mode,
            ..Default::default()
        }));
        for cols in [1, 20, 40, 80, 160] {
            pair.render(12, cols);
        }
    }
}

#[test]
fn compact_bar_wasm_deno_tooltip_pipes_and_lifecycle() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "compact_bar_wasm_deno_tooltip_pipes_and_lifecycle",
    );
    let mut startup = replay(&[("is_tooltip", "true")], "");
    startup.event(Event::ModeUpdate(ModeInfo {
        mode: InputMode::Pane,
        ..Default::default()
    }));
    startup.event(Event::InitialKeybinds(shipped(InputMode::Pane).keybinds));
    startup.render(4, 8);
    startup.event(Event::ModeUpdate(ModeInfo {
        mode: InputMode::Tab,
        ..Default::default()
    }));
    startup.render(24, 120);

    let mut main = replay(&[("tooltip", "Ctrl t")], "");
    for active in [0, 1] {
        main.event(Event::TabUpdate(tabs(&["main", "other"], active)));
        for own_tab in [0, 1] {
            for tooltip in [false, true] {
                main.event(Event::PaneUpdate(manifest(own_tab, tooltip)));
                main.event(Event::PaneUpdate(manifest(own_tab, tooltip)));
                main.render(1, 120);
                for private in [false, true] {
                    for client in [None, Some("0"), Some("1")] {
                        main.pipe(message("toggle_tooltip", private, client));
                    }
                }
            }
        }
    }
    main.pipe(message("unrelated", true, Some("0")));
    main.event(Event::PaneUpdate(PaneManifest::default()));
    main.pipe(message("toggle_tooltip", true, Some("0")));
    for base_mode in [None, Some(InputMode::Locked), Some(InputMode::Pane)] {
        for mode in InputMode::iter() {
            let mut info = shipped(mode);
            info.base_mode = base_mode;
            main.event(Event::ModeUpdate(info.clone()));
            main.event(Event::ModeUpdate(info));
        }
    }
    for persisted in [false, true] {
        let mut tooltip = replay(&[("is_tooltip", "true"), ("tooltip", "Ctrl t")], "");
        tooltip.pipe(message("toggle_persisted_tooltip", false, None));
        tooltip.pipe(message("unrelated", true, None));
        if persisted {
            tooltip.pipe(message("toggle_persisted_tooltip", true, None));
        }
        for mode in [
            InputMode::Pane,
            InputMode::Tab,
            InputMode::Normal,
            InputMode::Locked,
        ] {
            tooltip.event(Event::ModeUpdate(shipped(mode)));
        }
        for active in [0, 1, 1, 0] {
            let mut tabs = tabs(&["main", "other"], active);
            tabs[active].display_area_rows = RowCount::new(active * 10);
            tooltip.event(Event::TabUpdate(tabs));
            tooltip.event(Event::ModeUpdate(shipped(InputMode::Pane)));
        }
        for event in [
            Event::CopyToClipboard(CopyDestination::System),
            Event::SystemClipboardFailure,
            Event::InputReceived,
            Event::Mouse(Mouse::ScrollUp(1)),
            Event::Mouse(Mouse::ScrollDown(1)),
            Event::Mouse(Mouse::LeftClick(0, 0)),
        ] {
            tooltip.event(event);
        }
        tooltip.pipe(message("toggle_persisted_tooltip", true, None));
    }
}

fn compact_cells(
    mode: &ModeInfo,
    grid_arrows: bool,
    rows: usize,
    cols: usize,
    frame: &str,
) -> Vec<Vec<TerminalCharacter>> {
    let mut grid = Grid::new(
        rows + 1,
        cols,
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        mode.style,
        false,
        grid_arrows,
        true,
        true,
        false,
    );
    vte::Parser::new().advance(
        &mut grid,
        format!("\x1b[{};1H{}\x1b[1;1H{frame}", rows + 1, "!".repeat(cols)).as_bytes(),
    );
    let cells = grid.as_character_lines();
    assert_eq!(
        compact_line(&cells[rows]),
        "!".repeat(cols),
        "viewport guard row"
    );
    cells
}

fn compact_line(row: &[TerminalCharacter]) -> String {
    row.iter().map(TerminalCharacter::text).collect()
}

fn compact_cell(row: &[TerminalCharacter], column: usize) -> &TerminalCharacter {
    let mut x = 0;
    for cell in row {
        if x == column {
            return cell;
        }
        x += cell.width();
    }
    panic!(
        "no rendered cell starts at column {column}, row {:?}",
        compact_line(row)
    )
}

fn compact_bindings(
    mode: InputMode,
    keys: impl IntoIterator<Item = (char, Vec<Action>)>,
) -> ModeInfo {
    let mut mode = ModeInfo {
        mode,
        keybinds: vec![(
            mode,
            keys.into_iter()
                .map(|(key, actions)| (KeyWithModifier::new(BareKey::Char(key)), actions))
                .collect(),
        )],
        ..Default::default()
    };
    rgb_theme(&mut mode);
    mode
}

fn compact_shipped(mode: InputMode) -> ModeInfo {
    let mut mode = ModeInfo {
        mode,
        keybinds: yinz_config::config::Config::from_default_assets()
            .unwrap()
            .keybinds
            .to_keybinds_vec(),
        ..Default::default()
    };
    for (_, keys) in &mut mode.keybinds {
        keys.sort_by(|(left, _), (right, _)| left.cmp(right));
    }
    rgb_theme(&mut mode);
    mode
}

fn host_name(columns: std::ops::Range<usize>) -> Region {
    Region {
        columns,
        target: Target::HostName,
    }
}

#[test]
fn rust_compact_bar_cells_and_targets() {
    let mut mode = compact_shipped(InputMode::Normal);
    mode.session_name = Some("child".into());
    mode.session_ancestry = vec!["root".into()];
    mode.host_fullscreen = Some(true);
    let mut tabs = tabs(
        &[
            "first-tab-with-a-long-title-on-the-left",
            "main",
            "rightmost-tab-with-a-long-title-on-the-right",
            "last",
        ],
        1,
    );
    tabs[1].other_focused_clients = vec![ClientId::new(30), ClientId::new(48)];
    tabs[1].other_focused_client_slots = vec![yinz_types::multiplayer::ColorSlot::new(3), None];
    for arrows in [false, true] {
        mode.update_arrow_fonts(arrows);
        for cols in [50 + usize::from(arrows) * 6, 160] {
            let rust = render_bar(&mode, &tabs, "node", None, false, cols);
            assert_eq!(rust.regions[0], host_name(0..6));
            assert_eq!(rust.regions[1].target, Target::HostSession);
            let expected = if cols < 160 { 3 } else { 4 };
            assert_eq!(rust.regions.len(), expected + 2);
            for (region, tab) in rust.regions[2..].iter().zip(&tabs) {
                assert_eq!(region.target, Target::Tab(tab.position));
            }
            let cells = compact_cells(&mode, arrows, 1, cols, &rust.output);
            assert!(compact_line(&cells[0]).starts_with(" node (root ▸ child) "));
            assert!(compact_line(&cells[0]).contains("main"));
            if cols < 160 {
                assert!(compact_line(&cells[0]).contains("← +1"));
                assert!(compact_line(&cells[0]).contains("+2 →"));
            }
        }
    }
}

#[test]
fn rust_compact_tooltip_shipped_shortcuts() {
    for (input_mode, size) in [
        (InputMode::Normal, (1, 150)),
        (InputMode::Pane, (11, 72)),
        (InputMode::Tab, (11, 43)),
        (InputMode::Resize, (5, 57)),
        (InputMode::Scroll, (9, 72)),
        (InputMode::Search, (11, 58)),
        (InputMode::Session, (5, 29)),
    ] {
        let mut mode = compact_shipped(input_mode);
        mode.update_arrow_fonts(true);
        let rust = TooltipLayout::new(&mode);
        let (height, width) = rust.preferred_size();
        assert_eq!((height, width), size, "{input_mode:?}");
        let cells = compact_cells(&mode, true, height, width, &rust.render(height, width));
        assert!(cells[..height]
            .iter()
            .any(|row| !compact_line(row).trim().is_empty()));
    }
}

#[test]
fn rust_compact_agent_launch_label_keeps_payload_grouping() {
    let launch = |cwd: bool, should_float| Action::LaunchPlugin {
        plugin: RunPluginOrAlias::Alias(PluginAlias::new(
            "new-agent",
            &None,
            cwd.then(|| "/tmp/alias".into()),
        )),
        should_float,
        should_open_in_place: false,
        close_replaced_pane: cwd,
        skip_cache: false,
        cwd: cwd.then(|| "/tmp/launch".into()),
        no_focus: cwd,
        tab_id: cwd.then(|| TabId::new(7)),
    };
    let mode = compact_bindings(
        InputMode::Agent,
        [
            ('a', vec![launch(false, false)]),
            ('b', vec![launch(true, false)]),
            ('c', vec![launch(false, true)]),
            (
                'o',
                vec![
                    Action::SwitchToMode {
                        input_mode: InputMode::Normal,
                    },
                    Action::OpenAgents,
                ],
            ),
        ],
    );
    let rust = TooltipLayout::new(&mode);
    let (rows, cols) = rust.preferred_size();
    let cells = compact_cells(&mode, true, rows, cols, &rust.render(rows, cols));
    assert_eq!(compact_line(&cells[1]).trim_end(), "<a>/<b> - New agent");
    assert_eq!(compact_line(&cells[2]).trim_end(), "<o>     - Agents");

    let mode = compact_shipped(InputMode::Agent);
    let rust = TooltipLayout::new(&mode);
    let (rows, cols) = rust.preferred_size();
    assert_eq!((rows, cols), (4, 15));
    let cells = compact_cells(&mode, true, rows, cols, &rust.render(rows, cols));
    assert_eq!(compact_line(&cells[1]), "<n> - New agent");
    assert_eq!(compact_line(&cells[2]).trim_end(), "<a> - Agents");
}

#[test]
fn rust_compact_narrow_tooltip_keeps_shipped_pane_action_labels() {
    let mode = compact_shipped(InputMode::Pane);
    let tooltip = TooltipLayout::new(&mode);
    let (rows, preferred) = tooltip.preferred_size();
    assert!(preferred > 47);
    for cols in [23, 30, 40, 44, 47, preferred] {
        let cells = compact_cells(&mode, true, rows, cols, &tooltip.render(rows, cols));
        let lines = cells
            .iter()
            .map(|row| compact_line(row))
            .collect::<Vec<_>>();
        assert!(
            lines.iter().any(|line| {
                line.trim_start()
                    .strip_prefix("<f>")
                    .is_some_and(|label| label.trim() == "- Toggle fullscreen")
            }),
            "{cols} columns: {lines:?}"
        );
        assert!(lines
            .iter()
            .any(|line| line.trim_end().ends_with("- Move focus")));
        if cols == 30 {
            assert!(
                lines
                    .iter()
                    .any(|line| line == "<w> - Show/hide floating panes"),
                "{cols} columns: {lines:?}"
            );
        } else if cols > 30 {
            assert!(
                lines.iter().any(|line| {
                    line.trim_start()
                        .strip_prefix("<Alt f>/<w>")
                        .is_some_and(|label| label.trim() == "- Show/hide floating panes")
                }),
                "{cols} columns: {lines:?}"
            );
        }
    }
}

#[test]
fn rust_compact_narrow_tooltip_keeps_complete_shipped_tab_shortcuts() {
    let mut mode = compact_shipped(InputMode::Tab);
    mode.tab_groups = Some(true);
    let tooltip = TooltipLayout::new(&mode);
    let (rows, _) = tooltip.preferred_size();
    for cols in 33..=35 {
        let cells = compact_cells(&mode, true, rows, cols, &tooltip.render(rows, cols));
        let lines: Vec<_> = cells.iter().map(|row| compact_line(row)).collect();
        for expected in [
            "<TAB> - Circle tab focus",
            "<{> - Move pane to adjacent group",
        ] {
            assert!(
                lines.iter().any(|line| line.trim() == expected),
                "{cols} columns: {lines:?}"
            );
        }
    }
}

#[test]
fn rust_compact_ribbons_fit_both_client_and_grid_arrow_mismatches() {
    let mut mode = compact_bindings(
        InputMode::Normal,
        [(
            'p',
            vec![Action::SwitchToMode {
                input_mode: InputMode::Pane,
            }],
        )],
    );
    let tabs = tabs(&["a"], 0);
    for (arrows, width) in [(false, 8), (true, 10)] {
        mode.update_arrow_fonts(arrows);
        let tooltip = TooltipLayout::new(&mode);
        assert_eq!(tooltip.preferred_size(), (1, width));
        let edge = if arrows { "" } else { "" };
        let exact = compact_cells(&mode, !arrows, 1, width, &tooltip.render(1, width));
        assert_eq!(compact_line(&exact[0]), format!("p {edge} Pane {edge}"));
        let short = compact_cells(&mode, !arrows, 1, width - 1, &tooltip.render(1, width - 1));
        assert_eq!(compact_line(&short[0]).trim_end(), "...");

        let hint = format!("? {edge} Tooltip {edge}");
        let tab_end = 17 + usize::from(arrows) * 2;
        let width = tab_end + hint.chars().count();
        let frame = render_bar(&mode, &tabs, "", Some("?"), true, width);
        assert_eq!(
            frame.regions,
            [
                host_name(0..6),
                Region {
                    columns: 14..tab_end,
                    target: Target::Tab(TabPosition::new(0))
                }
            ]
        );
        let exact = compact_cells(&mode, !arrows, 1, width, &frame.output);
        assert!(compact_line(&exact[0]).ends_with(&hint));
        let tooltip_t = compact_cell(&exact[0], tab_end + 3 + usize::from(arrows));
        assert_eq!(tooltip_t.character, 'T');
        assert_eq!(
            tooltip_t.styles.background,
            Some(mode.style.colors.ribbon_selected.background.into())
        );
        let frame = render_bar(&mode, &tabs, "", Some("?"), true, width - 1);
        let short = compact_cells(&mode, !arrows, 1, width - 1, &frame.output);
        assert_eq!(
            compact_line(&short[0]).trim_end(),
            format!(" Yinz  NORMAL {edge} a {edge}").trim_end()
        );
    }
}

#[test]
fn rust_compact_control_key_escapes_stay_inside_their_cells() {
    let new_pane = Action::NewPane {
        direction: None,
        pane_name: None,
        start_suppressed: false,
    };
    let mut normal = compact_bindings(
        InputMode::Normal,
        [(
            '\u{8}',
            vec![Action::SwitchToMode {
                input_mode: InputMode::Pane,
            }],
        )],
    );
    normal.update_arrow_fonts(false);
    let tooltip = TooltipLayout::new(&normal);
    assert_eq!(tooltip.preferred_size(), (1, 12));
    let frame = format!("\x1b[1;2H#{0}", tooltip.render(1, 16));
    let cells = compact_cells(&normal, true, 1, 16, &frame);
    assert_eq!(compact_line(&cells[0]).trim_end(), r" #\u{8}  Pane");
    assert_eq!(compact_cell(&cells[0], 9).character, 'P');

    let mode = compact_bindings(InputMode::Pane, [('\u{8}', vec![new_pane])]);
    let tooltip = TooltipLayout::new(&mode);
    assert_eq!(tooltip.preferred_size(), (3, 18));
    let frame = format!("\x1b[2;2H#{}", tooltip.render(2, 22));
    let cells = compact_cells(&mode, true, 2, 22, &frame);
    assert_eq!(compact_line(&cells[1]).trim_end(), r" #<\u{8}> - New pane");
    assert_eq!(compact_cell(&cells[1], 10).character, '-');
}

#[test]
fn rust_compact_wide_keys_tables_and_single_row_fallback_use_the_viewport() {
    let mut mode = compact_bindings(
        InputMode::Normal,
        [
            (
                '界',
                vec![Action::SwitchToMode {
                    input_mode: InputMode::Pane,
                }],
            ),
            ('q', vec![Action::Quit]),
        ],
    );
    mode.update_arrow_fonts(false);
    let tooltip = TooltipLayout::new(&mode);
    assert_eq!(tooltip.preferred_size(), (1, 18));
    let cells = compact_cells(&mode, true, 1, 18, &tooltip.render(1, 18));
    assert_eq!(compact_cell(&cells[0], 0).width(), 2);
    assert_eq!(compact_cell(&cells[0], 4).character, 'P');
    assert_eq!(compact_cell(&cells[0], 10).character, 'q');
    assert_eq!(compact_cell(&cells[0], 13).character, 'Q');
    let cells = compact_cells(&mode, true, 1, 10, &tooltip.render(1, 10));
    assert_eq!(compact_cell(&cells[0], 9).character, '.');

    let mode = compact_bindings(
        InputMode::Pane,
        [(
            '界',
            vec![Action::NewPane {
                direction: None,
                pane_name: None,
                start_suppressed: false,
            }],
        )],
    );
    let tooltip = TooltipLayout::new(&mode);
    assert_eq!(tooltip.preferred_size(), (3, 15));
    for (cols, expected) in [(15, "<界> - New pane"), (14, "<界> - New pa…")] {
        let cells = compact_cells(&mode, true, 2, cols, &tooltip.render(2, cols));
        assert_eq!(compact_line(&cells[1]), expected);
        assert_eq!(compact_cell(&cells[1], 1).width(), 2);
        assert_eq!(compact_cell(&cells[1], 5).character, '-');
    }

    let mode = ModeInfo {
        mode: InputMode::RenamePane,
        ..mode
    };
    let tooltip = TooltipLayout::new(&mode);
    assert_eq!(tooltip.preferred_size(), (3, 16));
    let cells = compact_cells(&mode, true, 1, 16, &tooltip.render(1, 16));
    assert_eq!(compact_line(&cells[0]), "Renaming pane...");
}

#[test]
fn rust_compact_narrow_tabs_and_breadcrumb_keep_their_cells() {
    let mut mode = ModeInfo::default();
    mode.update_arrow_fonts(false);
    let short = tabs(&["a", "b"], 0);
    let frame = render_bar(&mode, &short, "", None, false, 20);
    let cells = compact_cells(&mode, true, 1, 20, &frame.output);
    assert_eq!(compact_line(&cells[0]), " Yinz  NORMAL  a  b ");
    assert_eq!(frame.regions[0], host_name(0..6));
    assert_eq!(frame.regions[2].columns, 17..20);

    mode.host_fullscreen = Some(true);
    mode.session_ancestry = vec!["host".into()];
    mode.session_name = Some("\u{301}child".into());
    let tabs = tabs(&["界", "b"], 0);
    let frame = render_bar(&mode, &tabs, "", None, false, 38);
    let cells = compact_cells(&mode, true, 1, 38, &frame.output);
    assert_eq!(frame.regions[0], host_name(0..6));
    assert_eq!(
        frame.regions[1],
        Region {
            columns: 6..14,
            target: Target::HostSession
        }
    );
    assert_eq!(compact_cell(&cells[0], 13).text(), " ");
    assert_eq!(compact_cell(&cells[0], 14).text(), "◌\u{301}");
    assert_eq!(frame.regions[2].columns, 30..34);
    assert_eq!(compact_cell(&cells[0], 31).text(), "界");
    assert_eq!(compact_cell(&cells[0], 31).width(), 2);
    assert_eq!(frame.regions[3].columns, 34..37);
}

#[test]
fn rust_compact_replaces_overflow_markers_with_fitting_tab_groups() {
    let mut mode = ModeInfo::default();
    mode.update_arrow_fonts(false);
    for (names, active, expected, bounds) in [
        (
            ["b", "c", "a", "longrighttab"],
            2,
            " b  c  a  +1 → ",
            [14, 17, 20, 23, 29],
        ),
        (
            ["longlefttab", "a", "c", "b"],
            1,
            " ← +1  a  c  b ",
            [14, 20, 23, 26, 29],
        ),
    ] {
        let tabs = tabs(&names, active);
        for cols in 29..=32 {
            let frame = render_bar(&mode, &tabs, "", None, false, cols);
            let cells = compact_cells(&mode, true, 1, cols, &frame.output);
            assert_eq!(
                compact_line(&cells[0]),
                format!(" Yinz  NORMAL {expected}{}", " ".repeat(cols - 29))
            );
            assert_eq!(frame.regions.len(), 1 + tabs.len());
            assert_eq!(frame.regions[0], host_name(0..6));
            for (index, region) in frame.regions[1..].iter().enumerate() {
                assert_eq!(region.columns, bounds[index]..bounds[index + 1]);
                assert_eq!(region.target, Target::Tab(tabs[index].position));
            }
        }
    }

    let tabs = tabs(&["leftxx", "a", "b", "cc"], 1);
    for cols in 22..=24 {
        let frame = render_bar(&mode, &tabs, "", None, false, cols);
        let cells = compact_cells(&mode, true, 1, cols, &frame.output);
        let (left, bounds) = if cols == 24 {
            (" leftxx ", [6, 14, 17, 20, 24])
        } else {
            (" ← +1 ", [6, 12, 15, 18, 22])
        };
        assert_eq!(
            compact_line(&cells[0]),
            format!(" Yinz {left} a  b  cc {}", " ".repeat(cols - bounds[4])),
            "{cols} columns"
        );
        assert_eq!(frame.regions.len(), 1 + tabs.len());
        assert_eq!(frame.regions[0], host_name(0..6));
        for (index, region) in frame.regions[1..].iter().enumerate() {
            assert_eq!(region.columns, bounds[index]..bounds[index + 1]);
            assert_eq!(region.target, Target::Tab(tabs[index].position));
        }
    }
}

#[test]
fn rust_compact_prefix_and_fullscreen_keep_the_active_tab_named() {
    let mut mode = ModeInfo::default();
    let mut tabs = tabs(&["a", "b"], 0);
    for arrows in [false, true] {
        mode.update_arrow_fonts(arrows);
        let edge_cells = usize::from(arrows) * 2;
        for (cols, fullscreen, shows_flag, start) in [
            (24, false, false, 14),
            (24, true, false, 14),
            (29, true, false, 14),
            (30, true, true, 6),
        ] {
            let cols = cols + edge_cells;
            tabs[0].is_fullscreen_active = fullscreen;
            let frame = render_bar(&mode, &tabs, "", None, false, cols);
            let cells = compact_cells(&mode, !arrows, 1, cols, &frame.output);
            let end = start + 3 + edge_cells + if shows_flag { " (FULLSCREEN)".len() } else { 0 };
            assert_eq!(frame.regions[0], host_name(0..6));
            assert_eq!(
                frame.regions[1],
                Region {
                    columns: start..end,
                    target: Target::Tab(tabs[0].position),
                }
            );
            assert_eq!(
                compact_cell(&cells[0], start + 1 + usize::from(arrows)).text(),
                "a"
            );
            assert_eq!(compact_line(&cells[0]).contains("(FULLSCREEN)"), shows_flag);
            let neighbor = &frame.regions[2];
            assert_eq!(neighbor.target, Target::Tab(tabs[1].position));
            assert_eq!(neighbor.columns, end..end + 3 + edge_cells);
        }
    }

    mode.update_arrow_fonts(false);
    mode.session_name = Some("dedicated-build-worker".into());
    tabs[0].is_fullscreen_active = false;
    for cols in 13..=48 {
        let frame = render_bar(&mode, &tabs, "buildbox", None, false, cols);
        let cells = compact_cells(&mode, true, 1, cols, &frame.output);
        // The name gets what the two tabs leave.
        assert_eq!(frame.regions[0], host_name(0..(cols - 6).min(10)));
        let region = &frame.regions[1];
        assert_eq!(region.target, Target::Tab(tabs[0].position));
        assert_eq!(region.columns.len(), 3);
        assert_eq!(
            compact_cell(&cells[0], region.columns.start + 1).text(),
            "a"
        );
        let line = compact_line(&cells[0]);
        assert_eq!(line.contains("(dedicated-build-worker)"), cols >= 40);
        assert_eq!(
            line.contains("NORMAL"),
            (24..40).contains(&cols) || cols >= 48
        );
    }
    tabs[0].name = "界x".into();
    let frame = render_bar(&mode, &tabs, "buildbox", None, false, 37);
    let cells = compact_cells(&mode, true, 1, 37, &frame.output);
    assert_eq!(frame.regions[0], host_name(0..10));
    assert_eq!(frame.regions[1].columns, 18..23);
    assert_eq!(compact_cell(&cells[0], 19).text(), "界");

    mode.mode = InputMode::Locked;
    tabs[0].name = "a".into();
    for cols in 14..=48 {
        let frame = render_bar(&mode, &tabs, "buildbox", None, false, cols);
        let cells = compact_cells(&mode, true, 1, cols, &frame.output);
        let line = compact_line(&cells[0]);
        assert!(line.contains(" LOCKED  a  b "), "{cols} columns: {line:?}");
        assert_eq!(line.contains("(dedicated-build-worker)"), cols >= 48);
        let start = line[..line.find(" a  b ").unwrap()].chars().count();
        // The label of the mode goes before the host name's.
        let (host, tab_regions) = frame.regions.split_at(usize::from(cols > 14));
        assert!(host
            .iter()
            .all(|host| *host == host_name(0..(cols - 14).min(10))));
        assert_eq!(tab_regions.len(), 2);
        for (index, region) in tab_regions.iter().enumerate() {
            assert_eq!(region.columns, start + index * 3..start + (index + 1) * 3);
            assert_eq!(region.target, Target::Tab(tabs[index].position));
        }
        if cols == 40 {
            assert_eq!(line, " buildbox (dedicated-bui…) LOCKED  a  b ");
        }
    }
}

#[test]
fn rust_compact_tab_targets_survive_hostname_and_mode_label_resize() {
    let mut mode = ModeInfo::default();
    mode.update_arrow_fonts(false);
    mode.style.hide_session_name = true;
    for (host, active_name, neighbor, expected_next, widths) in [
        ("build-worker-01-replica-west", "a", "b", " b ", 25..=34),
        ("buildbox", "a", "b", " b ", 20..=24),
        ("buildbox", "a", "a-long-neighbor-name", " +1 → ", 20..=26),
        ("界界界界界界界界界界界界", "abc", "b", " b ", 16..=19),
    ] {
        let tabs = tabs(&[active_name, neighbor], 0);
        for cols in widths {
            let frame = render_bar(&mode, &tabs, host, None, false, cols);
            let cells = compact_cells(&mode, true, 1, cols, &frame.output);
            let [name, active, next] = frame.regions.as_slice() else {
                panic!("{host} at {cols} columns: {:?}", frame.regions);
            };
            assert_eq!(*name, host_name(0..name.columns.end));
            assert!(name.columns.end <= active.columns.start);
            let whole = name.columns.end == yinz_types::tab_bar::cell_width(host) + 2;
            assert_eq!(
                compact_cell(&cells[0], name.columns.end - 1).text(),
                if whole { " " } else { "…" }
            );
            assert_eq!(active.target, Target::Tab(tabs[0].position));
            assert_eq!(next.target, Target::Tab(tabs[1].position));
            assert_eq!(active.columns.end, next.columns.start);
            let active_text: String = active
                .columns
                .clone()
                .map(|col| compact_cell(&cells[0], col).text())
                .collect();
            assert_eq!(active_text, format!(" {active_name} "));
            let next_text: String = next
                .columns
                .clone()
                .map(|col| compact_cell(&cells[0], col).text())
                .collect();
            assert_eq!(next_text, expected_next);
            if host.starts_with("build-worker") {
                assert_eq!(active.columns.start, cols - 6);
                assert_eq!(
                    compact_cell(&cells[0], active.columns.start - 1).text(),
                    "…"
                );
            }
        }
    }

    let long = tabs(&["abcdefghij", "long-neighbor"], 0);
    for (cols, active) in [(15, " abcdef… "), (16, " abcdefg… ")] {
        let frame = render_bar(&mode, &long, "node", None, false, cols);
        let cells = compact_cells(&mode, true, 1, cols, &frame.output);
        assert_eq!(compact_line(&cells[0]), format!("{active} +1 → "));
        assert_eq!(
            frame.regions,
            [
                Region {
                    columns: 0..cols - 6,
                    target: Target::Tab(long[0].position)
                },
                Region {
                    columns: cols - 6..cols,
                    target: Target::Tab(long[1].position)
                },
            ]
        );
    }

    mode.style.hide_session_name = false;
    mode.host_fullscreen = Some(true);
    mode.session_ancestry = vec!["root".into()];
    mode.session_name = Some("child".into());
    for (cols, child, active, status, active_start) in [
        (24, "chi…", " a… ", "", 14),
        (25, "child", " a… ", "", 15),
        (26, "child", " ab… ", "", 15),
        (27, "child", " abc… ", "", 15),
        (34, "child", " ab… ", " LOCKED ", 23),
    ] {
        mode.mode = if status.is_empty() {
            InputMode::Normal
        } else {
            InputMode::Locked
        };
        let frame = render_bar(&mode, &long, "node", None, false, cols);
        let cells = compact_cells(&mode, true, 1, cols, &frame.output);
        assert_eq!(
            compact_line(&cells[0]),
            format!("(root ▸ {child}) {status}{active} +1 → ")
        );
        assert_eq!(
            frame.regions,
            [
                Region {
                    columns: 0..8,
                    target: Target::HostSession
                },
                Region {
                    columns: active_start..cols - 6,
                    target: Target::Tab(long[0].position)
                },
                Region {
                    columns: cols - 6..cols,
                    target: Target::Tab(long[1].position)
                },
            ]
        );
    }
    mode.mode = InputMode::Normal;
    for (neighbor, next_text, tab_cols) in [("b", " b ", 6), ("long-neighbor", " +1 → ", 9)] {
        let tabs = tabs(&["a", neighbor], 0);
        for (breadcrumb_cols, child) in [(10, ""), (11, "…"), (12, "c…")] {
            let cols = breadcrumb_cols + tab_cols;
            let frame = render_bar(&mode, &tabs, "node", None, false, cols);
            let cells = compact_cells(&mode, true, 1, cols, &frame.output);
            let line = compact_line(&cells[0]);
            assert!(
                line.trim_end()
                    .ends_with(format!(" a {next_text}").trim_end()),
                "{line:?}"
            );
            assert_eq!(frame.regions.len(), 3);
            if child.is_empty() {
                assert_eq!(frame.regions[0], host_name(0..6));
            } else {
                assert_eq!(line, format!("(root ▸ {child})  a {next_text}"));
                assert_eq!(
                    frame.regions[0],
                    Region {
                        columns: 0..8,
                        target: Target::HostSession,
                    }
                );
            }
            assert_eq!(frame.regions[1].target, Target::Tab(tabs[0].position));
            assert_eq!(frame.regions[2].target, Target::Tab(tabs[1].position));
        }
        for cols in 24..=27 {
            let frame = render_bar(&mode, &tabs, "node", None, false, cols);
            let cells = compact_cells(&mode, true, 1, cols, &frame.output);
            let host_width = cols - 15 - tab_cols;
            let (name, shown) = frame.regions.split_at(usize::from(host_width > 0));
            assert!(name.iter().all(|name| *name == host_name(0..host_width)));
            let [host, active, next] = shown else {
                panic!("{neighbor} at {cols} columns: {:?}", frame.regions);
            };
            assert_eq!(host.target, Target::HostSession);
            assert_eq!(host.columns, host_width..host_width + 8);
            assert_eq!(active.target, Target::Tab(tabs[0].position));
            assert_eq!(active.columns, host_width + 15..host_width + 18);
            assert_eq!(next.target, Target::Tab(tabs[1].position));
            assert_eq!(next.columns, active.columns.end..cols);
            let line = compact_line(&cells[0]);
            assert!(
                line.ends_with(&format!("(root ▸ child)  a {next_text}")),
                "{line:?}"
            );
            if host_width < 6 && host_width > 0 {
                assert_eq!(compact_cell(&cells[0], host_width - 1).text(), "…");
            }
        }
    }
}

#[test]
fn compact_bar_resize_clicks() {
    let mut bar = sdk(&[], "node", 1);
    let mut mode = ModeInfo {
        mode: InputMode::Locked,
        host_fullscreen: Some(true),
        session_name: Some("child".into()),
        session_ancestry: vec!["very-long-ancestor-session-name".into()],
        ..Default::default()
    };
    for arrows in [false, true] {
        mode.update_arrow_fonts(arrows);
        bar.update(CLIENT, Event::ModeUpdate(mode.clone())).unwrap();
        for neighbor in ["b", "long-neighbor"] {
            let mut tabs = tabs(&["界abcdefghi", neighbor], 0);
            tabs[1].position = TabPosition::new(8);
            bar.update(CLIENT, Event::TabUpdate(tabs)).unwrap();
            let (wide, narrow, label) = if neighbor == "b" {
                (56, 16, " b ")
            } else {
                (59, 19, " +1 → ")
            };
            let edges = usize::from(arrows) * 4;
            for width in [wide, narrow, wide] {
                let cols = width + edges;
                let output = frame(&mut bar, 1, cols);
                let cells = compact_cells(&mode, arrows, 1, cols, &output);
                let line = compact_line(&cells[0]);
                assert!(
                    line.contains(" LOCKED ") && line.contains("界…") && line.contains(label),
                    "{line:?}"
                );
                let next = cols - label.chars().count() - edges / 2;
                assert_eq!(
                    compact_cell(&cells[0], next + usize::from(arrows) + 1).character,
                    label.chars().nth(1).unwrap()
                );
                if width == wide {
                    assert!(
                        line.starts_with("(very-long-ancestor-session-name ▸ ch…"),
                        "{line}"
                    );
                    click(&mut bar, 0, Some(json!("FocusHostSession")));
                    click(&mut bar, 34, Some(json!("FocusHostSession")));
                    click(&mut bar, 35, None);
                } else {
                    assert!(!line.contains('▸'));
                    click(&mut bar, 0, None);
                }
                click(&mut bar, next - 1, None);
                click(&mut bar, next, Some(json!({"SwitchTabTo":9})));
                click(&mut bar, cols - 1, Some(json!({"SwitchTabTo":9})));
                click(&mut bar, cols, None);
            }
            assert!(frame(&mut bar, 0, wide + edges).is_empty());
            click(&mut bar, 0, None);
            click(&mut bar, wide + edges - 1, None);
        }
    }
    bar.verify().unwrap();
}

fn click(bar: &mut Harness<CompactBar>, col: usize, expected: Option<Value>) {
    let start = bar.commands().len();
    bar.update(CLIENT, Event::Mouse(Mouse::LeftClick(0, col)))
        .unwrap();
    let actual: Vec<_> = bar.commands()[start..]
        .iter()
        .map(|c| c.call.command.clone())
        .collect();
    assert_eq!(
        actual,
        expected.into_iter().collect::<Vec<_>>(),
        "column {col}"
    );
}

#[test]
fn compact_bar_invalid_updates_identity_wheel_and_feedback() {
    let mut bar = sdk(&[], "", 1);
    let mut list = tabs(&["main", "second"], 0);
    list[0].position = TabPosition::new(7);
    list[1].position = TabPosition::new(2);
    bar.update(CLIENT, Event::TabUpdate(list.clone())).unwrap();
    let line = frame(&mut bar, 1, 100);
    let col = compact_cells(&ModeInfo::default(), true, 1, 100, &line)[0]
        .iter()
        .position(|cell| cell.character == 's')
        .unwrap();
    for invalid in [vec![], tabs(&["ignored"], 1)] {
        assert!(
            !bar.update(CLIENT, Event::TabUpdate(invalid))
                .unwrap()
                .render_requested
        );
        click(&mut bar, col, Some(json!({"SwitchTabTo":3})));
    }
    list[0].tab_id = TabId::new(44);
    assert!(
        bar.update(CLIENT, Event::TabUpdate(list))
            .unwrap()
            .render_requested
    );
    click(&mut bar, col, None);
    for (mouse, n) in [(Mouse::ScrollUp(0), 3), (Mouse::ScrollDown(0), 8)] {
        bar.update(CLIENT, Event::Mouse(mouse)).unwrap();
        assert_eq!(
            bar.commands().last().unwrap().call.command,
            json!({"SwitchTabTo":n})
        );
    }
    for (dest, text) in [
        (CopyDestination::System, "Text copied to system clipboard"),
        (
            CopyDestination::Primary,
            "Text copied to system primary selection",
        ),
        (CopyDestination::Command, "Text piped to external command"),
    ] {
        bar.update(CLIENT, Event::CopyToClipboard(dest)).unwrap();
        bar.update(CLIENT, Event::SystemClipboardFailure).unwrap();
        let output = frame(&mut bar, 1, 100);
        assert_eq!(
            compact_line(&compact_cells(&ModeInfo::default(), true, 1, 100, &output)[0]).trim(),
            text
        );
        click(&mut bar, col, None);
        assert!(
            bar.update(CLIENT, Event::InputReceived)
                .unwrap()
                .render_requested
        );
        assert_eq!(frame(&mut bar, 1, 100), line);
    }
    bar.update(CLIENT, Event::SystemClipboardFailure).unwrap();
    let output = frame(&mut bar, 1, 100);
    assert!(
        compact_line(&compact_cells(&ModeInfo::default(), true, 1, 100, &output)[0])
            .starts_with(" Error using the system clipboard.")
    );
    bar.verify().unwrap();
}

#[test]
fn compact_bar_shared_clipboard_feedback() {
    let mut bar = sdk(&[("shared", "true"), ("tooltip", "Ctrl y")], "", 1);
    let peer = Actor {
        id: 2,
        generation: None,
    };
    let render = |bar: &mut Harness<CompactBar>, actor: Actor| {
        respond_as(bar, "", actor.id);
        let Ok(v1::Value::Frame(output)) = bar.render(actor, 1, 100).unwrap().value else {
            panic!("missing SDK frame")
        };
        compact_line(&compact_cells(&ModeInfo::default(), true, 1, 100, &output)[0])
    };
    for actor in [CLIENT, peer.clone()] {
        respond_as(&mut bar, "", actor.id);
        bar.update(
            actor.clone(),
            Event::TabUpdate(tabs(&["main", "second"], 0)),
        )
        .unwrap();
    }
    for (event, text) in [
        (
            Event::CopyToClipboard(CopyDestination::System),
            "Text copied to system clipboard",
        ),
        (
            Event::SystemClipboardFailure,
            "Error using the system clipboard.",
        ),
    ] {
        respond_as(&mut bar, "", CLIENT.id);
        assert!(bar.update(CLIENT, event).unwrap().render_requested);
        for actor in [CLIENT, peer.clone()] {
            assert_eq!(render(&mut bar, actor).trim(), text);
        }
        assert!(
            bar.update(peer.clone(), Event::InputReceived)
                .unwrap()
                .render_requested
        );
        for actor in [CLIENT, peer.clone()] {
            assert!(render(&mut bar, actor).contains("second"));
        }
    }
    bar.verify().unwrap();
}

#[test]
fn compact_tooltip_immediate_open_and_dismiss() {
    for first in ["legacy", "compact_open", "automatic"] {
        let mut bar = sdk(&[("is_tooltip", "true")], "", 1);
        let mut toggle = message("toggle_persisted_tooltip", true, None);
        let mut open = toggle.clone();
        if first == "automatic" {
            open.name = "launch_tooltip_if_not_launched".into();
            toggle.args.insert("compact_dismiss".into(), String::new());
        } else if first == "compact_open" {
            open.args.insert(first.into(), String::new());
        }
        let start = bar.commands().len();
        bar.pipe(CLIENT, open).unwrap();
        assert_eq!(bar.commands().len(), start);
        bar.pipe(CLIENT, toggle).unwrap();
        let closes = |bar: &Harness<CompactBar>| {
            bar.commands()
                .iter()
                .filter(|c| c.call.command == "CloseSelf")
                .count()
        };
        assert_eq!(closes(&bar), usize::from(first != "legacy"));
        bar.update(CLIENT, Event::ModeUpdate(ModeInfo::default()))
            .unwrap();
        assert_eq!(
            closes(&bar),
            match first {
                "automatic" => 2,
                "legacy" => 0,
                _ => 1,
            }
        );
        bar.verify().unwrap();
    }
}

#[test]
fn compact_tooltip_shared_actor_eligibility_and_detach() {
    let mut bar = sdk(&[("shared", " true "), ("tooltip", "Ctrl y")], "", 1);
    let peer = Actor {
        id: 2,
        generation: None,
    };
    bar.update(CLIENT, Event::PaneUpdate(manifest(0, false)))
        .unwrap();
    for (actor, active) in [(peer.clone(), 0), (CLIENT, 1)] {
        respond_as(&mut bar, "", actor.id);
        for _ in 0..2 {
            bar.pipe(actor.clone(), message("compact_attach", true, None))
                .unwrap();
        }
        let mut tabs = tabs(&["main", "second"], active);
        tabs[active].display_area_rows = RowCount::new(55 + active);
        bar.update(actor.clone(), Event::TabUpdate(tabs)).unwrap();
        bar.update(
            actor.clone(),
            Event::ModeUpdate(ModeInfo {
                mode: if active == 0 {
                    InputMode::Locked
                } else {
                    InputMode::Normal
                },
                ..Default::default()
            }),
        )
        .unwrap();
        if active == 1 {
            bar.pipe(actor.clone(), message("toggle_tooltip", true, Some("1")))
                .unwrap();
        }
    }
    respond_as(&mut bar, "", 2);
    for name in [
        "toggle_tooltip",
        "compact_detach",
        "compact_attach",
        "toggle_tooltip",
    ] {
        bar.pipe(peer.clone(), message(name, true, Some("2")))
            .unwrap();
    }
    let commands = |name: &str| {
        bar.commands()
            .iter()
            .filter_map(|c| c.call.command.get(name))
            .collect::<Vec<_>>()
    };
    let bindings = commands("Reconfigure");
    assert_eq!(bindings.len(), 3);
    assert_eq!(bindings[1], bindings[2]);
    assert!(bindings[1][0].as_str().unwrap().contains("payload \"2\""));
    let messages = commands("MessageToPlugin");
    assert_eq!(messages.len(), 1);
    let msg = messages[0];
    assert_eq!(msg["plugin_url"], "yinz:OWN_URL");
    assert!(msg["destination_plugin_id"].is_null());
    assert_eq!(msg["new_plugin_args"]["pane_title"], "Locked");
    assert_eq!(msg["floating_pane_coordinates"]["y"], json!({"Fixed":48}));
    assert_eq!(
        msg["plugin_config"],
        json!({"tooltip":"Ctrl y","shared":" true ","is_tooltip":"true"})
    );
    bar.verify().unwrap();
}

#[test]
fn compact_bar_private_binding_targets_only_one_instance() {
    let mut bars = [
        sdk(&[("tooltip", "Ctrl y")], "", 1),
        sdk(&[("tooltip", "Ctrl y")], "", 2),
    ];
    for (index, bar) in bars.iter_mut().enumerate() {
        bar.update(CLIENT, Event::TabUpdate(tabs(&["main"], 0)))
            .unwrap();
        bar.update(CLIENT, Event::PaneUpdate(manifest(0, false)))
            .unwrap();
        for private in [false, true] {
            bar.pipe(CLIENT, message("toggle_tooltip", private, Some("2")))
                .unwrap();
        }
        let sent = bar
            .commands()
            .iter()
            .filter(|c| c.call.command.get("MessageToPlugin").is_some())
            .count();
        assert_eq!(sent, index);
        bar.verify().unwrap();
    }
}

#[test]
fn compact_tooltip_initial_keys_and_rename_fallback() {
    for (initial_first, persisted) in [(false, false), (false, true), (true, true), (true, false)] {
        let mut bar = sdk(&[("is_tooltip", "true")], "", 1);
        if persisted {
            bar.pipe(CLIENT, message("toggle_persisted_tooltip", true, None))
                .unwrap();
        }
        let bindings = compact_bindings(
            InputMode::Pane,
            [('f', vec![Action::ToggleFocusFullscreen])],
        );
        let mut events = [
            Event::InitialKeybinds(bindings.keybinds.clone()),
            Event::ModeUpdate(ModeInfo {
                mode: InputMode::Pane,
                ..Default::default()
            }),
        ];
        if !initial_first {
            events.reverse();
        }
        for event in events {
            bar.update(CLIENT, event).unwrap();
        }
        let coords = bar
            .commands()
            .iter()
            .rev()
            .find_map(|c| {
                c.call
                    .command
                    .pointer("/ChangeFloatingPanesCoordinates/0/1")
            })
            .unwrap();
        let rows = coords["height"]["Fixed"].as_u64().unwrap() as usize - 2;
        let cols = coords["width"]["Fixed"].as_u64().unwrap() as usize - 2;
        let output = frame(&mut bar, rows, cols);
        assert!(compact_cells(&bindings, true, rows, cols, &output)
            .iter()
            .any(|row| compact_line(row).contains("Toggle fullscreen")));
        if !persisted {
            bar.verify().unwrap();
            continue;
        }
        let info = ModeInfo {
            mode: InputMode::RenamePane,
            ..Default::default()
        };
        bar.update(CLIENT, Event::ModeUpdate(info.clone())).unwrap();
        let output = frame(&mut bar, 10, 80);
        assert!(compact_cells(&info, true, 10, 80, &output)
            .iter()
            .any(|row| compact_line(row).contains("Renaming pane...")));
        assert!(!bar.commands().iter().any(|c| c.call.command == "CloseSelf"));
        bar.pipe(CLIENT, message("toggle_persisted_tooltip", true, None))
            .unwrap();
        assert_eq!(bar.commands().last().unwrap().call.command, "CloseSelf");
        bar.verify().unwrap();
    }
}
