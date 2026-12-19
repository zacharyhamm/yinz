//! Replay the original tab bar recordings against the Rust plugin. They predate tab groups, so
//! they cover a single row, and they used a 40-column name cap.
use super::{
    bar_parity::{rgb_theme, shipped, NOW},
    reference_trace::Trace,
    runtime_parity::{assert_same_cells, cells},
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use yinz_builtins::tab_bar::TabBar;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    v1, Actor, TypedReply,
};
use yinz_types::{
    data::{
        ClientId, Event, EventType, InputMode, ModeInfo, Mouse, PluginCommand, StyledText, TabInfo,
    },
    input::{actions::Action, options::PaneFrameStyle},
    internal_ids::TabPosition,
    keys::{BareKey, KeyWithModifier},
    tab_bar::TabGroupInfo,
    units::FractionalSeconds,
};

const RECORDED_NAME_CAP: usize = 40;
const JOINED_EMOJI: &str = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};

struct Replay {
    recording: Trace,
    plugin: Harness<TabBar>,
    hostname: String,
    mode: ModeInfo,
    /// The active tab, while the tabs include a joined emoji. See [`refitted`].
    emoji_active: Option<usize>,
    refitted_frames: usize,
    /// The refitted frames whose recorded row fills the column that the bar keeps free, or wraps.
    overrun_frames: usize,
    _root: tempfile::TempDir,
}

impl Replay {
    fn new(hostname: &str, hide_swap_layout: bool) -> Self {
        let configuration = BTreeMap::from([(
            "hide_swap_layout_indication".to_owned(),
            hide_swap_layout.to_string(),
        )]);
        let root = tempfile::tempdir().unwrap();
        let recording = Trace::new(
            "bars",
            "tab-bar",
            json!([configuration, hostname]),
            root.path(),
        );
        let plugin = TabBar::with_name_cap(RECORDED_NAME_CAP);
        let mut replay = Self {
            recording,
            plugin: Harness::start(plugin, parent()).unwrap(),
            hostname: hostname.into(),
            mode: ModeInfo::default(),
            emoji_active: None,
            refitted_frames: 0,
            overrun_frames: 0,
            _root: root,
        };
        replay.recorded(json!(["load"]));
        let done = replay.plugin.load(CLIENT, configuration, false).unwrap();
        assert!(done.loaded, "{done:?}");
        replay.plugin.verify_script().unwrap();
        replay
    }

    /// Returns the recorded result, and scripts the recorded commands, in order, as the only
    /// ones the plugin may send.
    fn recorded(&mut self, input: Value) -> Value {
        // The recordings share the status bar's clock and time zone.
        let (mut result, _) = self.recording.replay(json!([input, NOW, 19_800]), |_| {
            panic!("bar recordings have no host calls")
        });
        for command in result["commands"].as_array().unwrap() {
            if command == "GetPluginIds" {
                let ids = json!({"plugin_id": 0, "yinz_pid": 1, "initial_cwd": "/",
                    "client_id": 0, "hostname": self.hostname, "host_id": "test"});
                self.plugin.expect_raw(command.clone(), Ok(ids));
            } else {
                let command = serde_json::from_value(command.clone()).unwrap();
                let reply = match command {
                    PluginCommand::NewTab { .. } => TypedReply::NullableTabId(None),
                    _ => TypedReply::Unit(()),
                };
                self.plugin.expect(command, reply).unwrap();
            }
        }
        result["wasm"].take()
    }

    fn event(&mut self, event: Event) {
        if let Event::ModeUpdate(mode) = &event {
            self.mode = mode.clone();
        }
        let redraw = self.recorded(json!(["update", event]));
        let done = self.plugin.update(CLIENT, event.clone()).unwrap();
        assert_eq!(done.value, Ok(v1::Value::Unit), "{event:?}");
        assert_eq!(
            json!(done.render_requested),
            redraw,
            "update decision for {event:?}"
        );
        self.plugin
            .verify_script()
            .unwrap_or_else(|error| panic!("{event:?}: {error}"));
    }

    fn render(&mut self, rows: usize, cols: usize) {
        let recorded = self.recorded(json!(["render", rows, cols]));
        // The recordings have one row whatever the height.
        let done = self.plugin.render(CLIENT, rows, cols).unwrap();
        self.plugin.verify_script().unwrap();
        let Ok(v1::Value::Frame(frame)) = done.value else {
            panic!("missing frame: {done:?}")
        };
        if self
            .emoji_active
            .is_some_and(|active| refitted(&self.mode, active, cols))
        {
            let recorded = recorded.as_str().unwrap();
            let drawn = |frame: &str| cells(frame, rows, cols, &self.mode);
            let what = format!("{:?} {rows}x{cols}", self.mode.mode);
            assert!(recorded.contains(JOINED_EMOJI), "{what}: {recorded}");
            assert!(fits(&frame, rows, cols, &self.mode), "{what}: {frame}");
            assert!(drawn(recorded) != drawn(&frame), "{what}: {frame}");
            self.refitted_frames += 1;
            self.overrun_frames += usize::from(!fits(recorded, rows, cols - 1, &self.mode));
            return;
        }
        let cells = |frame: &str| cells(frame, rows.max(1), cols.max(1), &self.mode);
        assert_same_cells(
            &cells(recorded.as_str().unwrap()),
            &cells(&frame),
            &format!("{:?} {rows}x{cols}", self.mode.mode),
        );
    }
}

/// Whether a terminal this wide draws every row in place. A row that wraps moves the ones after it,
/// or scrolls the pane.
fn fits(frame: &str, rows: usize, cols: usize, mode: &ModeInfo) -> bool {
    let drawn = cells(frame, rows, cols, mode);
    let unbounded = cells(frame, rows, 1000, mode);
    drawn.len() == unbounded.len()
        && drawn
            .iter()
            .zip(&unbounded)
            .all(|(drawn, unbounded)| unbounded.starts_with(drawn))
}

fn tabs(names: &[&str], active: usize) -> Vec<TabInfo> {
    names
        .iter()
        .enumerate()
        .map(|(position, name)| TabInfo {
            position: TabPosition::new(position),
            name: (*name).into(),
            active: position == active,
            ..Default::default()
        })
        .collect()
}

fn widths(replay: &mut Replay) {
    for cols in 0..=180 {
        replay.render(1, cols);
    }
    for rows in [0, 2] {
        replay.render(rows, 240);
    }
}

/// The recorded plugin fitted names by their text width. The terminal places each code point of a
/// joined emoji by itself, so the family emoji fills six more columns than that and nearly all of
/// these recorded rows overran the pane. The Rust plugin leaves room for both widths.
fn refitted(mode: &ModeInfo, active: usize, cols: usize) -> bool {
    // The active first tab has no name, so renaming it draws a longer placeholder.
    let placeholder = mode.mode == InputMode::RenameTab;
    match (mode.capabilities.arrow_fonts, active) {
        (false, 0) => !placeholder && matches!(cols, 173..=180),
        (false, 3) => matches!(cols, 169..=180),
        (false, 6) => matches!(cols, 40..=50 | 82..=92 | 125..=135 | 169..=180),
        (true, 0) if placeholder => matches!(cols, 172..=180),
        (true, 0) => matches!(cols, 159..=167),
        (true, 3) => matches!(cols, 157..=168),
        (true, 6) => matches!(cols, 34..=42 | 74..=82 | 115..=123 | 157..=168),
        _ => unreachable!("not recorded"),
    }
}

#[test]
fn tab_bar_rust_plugin_matches_recorded_titles_overflow_and_modes() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "tab_bar_wasm_deno_titles_overflow_and_modes",
    );
    use strum::IntoEnumIterator;
    let mut replay = Replay::new("", false);
    replay.render(1, 80);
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
            replay.event(Event::ModeUpdate(info));
            for active in [0, 3, 6] {
                replay.event(Event::TabUpdate(tabs(&names, active)));
                replay.emoji_active = Some(active);
                if matches!(mode, InputMode::Normal | InputMode::RenameTab) {
                    widths(&mut replay);
                } else {
                    for cols in [0, 1, 15, 30, 60, 80, 120, 180, 240] {
                        replay.render(1, cols);
                    }
                }
            }
        }
    }
    // In the other four, at 168 columns, the finished recorded row fits. The emoji still leaves no
    // room for the next tab beside the overflow marker, so the bar stops there.
    assert_eq!((replay.refitted_frames, replay.overrun_frames), (317, 313));
}

/// Draws names with joined emoji, which fill more columns than their text width, in panes that are
/// only just wide enough for the active tab.
#[test]
fn tab_bar_rows_with_joined_emoji_never_wrap_in_a_narrow_pane() {
    let emoji = "👩\u{200d}💻";
    for simple in [false, true] {
        for rows in [1, 2] {
            let mut bar = Harness::start(TabBar::default(), parent()).unwrap();
            bar.expect_raw(
                json!("GetPluginIds"),
                Ok(
                    json!({"plugin_id": 0, "yinz_pid": 1, "initial_cwd": "/", "client_id": 0,
                    "hostname": emoji, "host_id": "test"}),
                ),
            );
            for command in [
                PluginCommand::SetSelectable(false),
                PluginCommand::Subscribe(
                    [
                        EventType::TabUpdate,
                        EventType::ModeUpdate,
                        EventType::Mouse,
                        EventType::InitialKeybinds,
                        EventType::ActivePaneScroll,
                        EventType::HintText,
                        EventType::Timer,
                        EventType::InputReceived,
                    ]
                    .into(),
                ),
            ] {
                bar.expect(command, TypedReply::Unit(())).unwrap();
            }
            assert!(bar.load(CLIENT, BTreeMap::new(), false).unwrap().loaded);
            let mut mode = shipped(InputMode::Normal);
            mode.capabilities.arrow_fonts = simple;
            mode.session_name = Some(emoji.into());
            bar.update(CLIENT, Event::ModeUpdate(mode.clone())).unwrap();
            let names = ["one", &emoji.repeat(8), JOINED_EMOJI, "e\u{301}界", "last"];
            // The host and session names take 13 columns. The shortest tab name takes eight, and a
            // group name one. Each has two spaces and two arrows, and the last column stays free.
            let arrows = if simple { 0 } else { 2 };
            let shortest = if rows == 1 { 8 } else { 1 };
            let narrowest = 13 + shortest + 2 + arrows + 1;
            for active in 0..names.len() {
                let mut tabs = tabs(&names, active);
                for tab in &mut tabs {
                    tab.active_swap_layout_name = Some(emoji.into());
                    // Two rows need several groups.
                    tab.group = Some(TabGroupInfo {
                        id: if rows == 1 {
                            0
                        } else {
                            tab.position.get() as u32 / 2
                        },
                        name: emoji.repeat(1 + tab.position.get()),
                    });
                }
                bar.update(CLIENT, Event::TabUpdate(tabs)).unwrap();
                for cols in narrowest..=120 {
                    let done = bar.render(CLIENT, rows, cols).unwrap();
                    let Ok(v1::Value::Frame(frame)) = done.value else {
                        panic!("missing frame: {done:?}")
                    };
                    assert_eq!(frame.contains("\r\n"), rows == 2);
                    assert!(
                        fits(&frame, rows, cols, &mode),
                        "tab {active} of a {rows}x{cols} pane: {:?}",
                        cells(&frame, rows, cols, &mode)
                            .iter()
                            .map(|row| row.iter().map(|cell| cell.character).collect())
                            .collect::<Vec<String>>()
                    );
                }
            }
        }
    }
}

#[test]
fn tab_bar_rust_plugin_matches_recorded_large_overflow_counters() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "tab_bar_wasm_deno_large_overflow_counters",
    );
    let mut replay = Replay::new("", false);
    for count in [12, 102, 10_002] {
        for active in [0, count - 1] {
            replay.event(Event::TabUpdate(tabs(&vec!["tab"; count], active)));
            replay.render(1, 80);
        }
    }
}

#[test]
fn tab_bar_rust_plugin_matches_recorded_markers_multiplayer_and_themes() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "tab_bar_wasm_deno_markers_multiplayer_and_themes",
    );
    let mut replay = Replay::new("host-日本", false);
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
            replay.event(Event::ModeUpdate(info));
            for active in 0..4 {
                let mut tabs = tabs(
                    &[
                        "one",
                        "two",
                        "three",
                        "very long active tab title that needs to be truncated",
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
                replay.event(Event::TabUpdate(tabs));
                widths(&mut replay);
            }
        }
    }
}

#[test]
fn tab_bar_rust_plugin_matches_recorded_mouse_ranges_and_breadcrumbs() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "tab_bar_wasm_deno_mouse_ranges_and_breadcrumbs",
    );
    let mut replay = Replay::new("host", false);
    for simple in [false, true] {
        for nested in [false, true] {
            for hide_name in [false, true] {
                let mut info = shipped(InputMode::Normal);
                info.capabilities.arrow_fonts = simple;
                info.session_name = Some("child".into());
                info.host_fullscreen = Some(nested);
                info.session_ancestry = vec!["root".into(), "parent-日本".into()];
                info.style.hide_session_name = hide_name;
                replay.event(Event::ModeUpdate(info));
                for active in [0, 2, 4] {
                    replay.event(Event::TabUpdate(tabs(
                        &["one", "two", "日本", "four", "five"],
                        active,
                    )));
                    for cols in [15, 30, 45, 60, 80, 120] {
                        replay.render(1, cols);
                        for col in 0..=cols + 1 {
                            replay.event(Event::Mouse(Mouse::Hover(0, col)));
                            replay.render(1, cols);
                            replay.event(Event::Mouse(Mouse::Hover(0, col)));
                            replay.event(Event::Mouse(Mouse::LeftClick(0, col)));
                        }
                        replay.event(Event::Mouse(Mouse::Hover(0, usize::MAX)));
                        replay.render(1, cols);
                    }
                    for mouse in [
                        Mouse::ScrollUp(2),
                        Mouse::ScrollDown(2),
                        Mouse::RightClick(0, 10),
                        Mouse::Hold(0, 10),
                        Mouse::Release(0, 10),
                    ] {
                        replay.event(Event::Mouse(mouse));
                    }
                }
            }
        }
    }
}

#[test]
fn tab_bar_rust_plugin_matches_recorded_swap_scroll_and_styled_hint_lifetimes() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "tab_bar_wasm_deno_swap_scroll_and_styled_hint_lifetimes",
    );
    for hidden in [false, true] {
        let mut replay = Replay::new("workstation", hidden);
        for simple in [false, true] {
            for dim in [false, true] {
                for frames in [None, Some(PaneFrameStyle::Full)] {
                    let mut info = shipped(InputMode::Normal);
                    info.capabilities.arrow_fonts = simple;
                    info.session_dimmed = Some(dim);
                    info.pane_frame_style = frames;
                    replay.event(Event::ModeUpdate(info));
                    for dirty in [false, true] {
                        for layout in [None, Some("vertical"), Some("日本straße")] {
                            let mut tabs = tabs(&["main", "other"], 0);
                            tabs[0].active_swap_layout_name = layout.map(str::to_owned);
                            tabs[0].is_swap_layout_dirty = dirty;
                            replay.event(Event::TabUpdate(tabs));
                            for scroll in [None, Some((0, 0)), Some((12, 100))] {
                                replay.event(Event::ActivePaneScroll(scroll));
                                for cols in [20, 40, 60, 80, 120] {
                                    replay.render(1, cols);
                                }
                            }
                            let hints = BTreeMap::from([
                                (
                                    4,
                                    StyledText {
                                        text: "日本".into(),
                                        indices: vec![vec![0], vec![1]],
                                    },
                                ),
                                (
                                    18,
                                    StyledText {
                                        text: "Styled hint text".into(),
                                        indices: vec![
                                            vec![0],
                                            vec![1],
                                            vec![2],
                                            vec![3],
                                            vec![4],
                                            vec![5],
                                            vec![6],
                                            vec![7],
                                            vec![8],
                                        ],
                                    },
                                ),
                            ]);
                            for event in [
                                Event::HintText(hints.clone()),
                                Event::HintText(hints.clone()),
                                Event::Timer(FractionalSeconds::new(5.0)),
                                Event::Timer(FractionalSeconds::new(5.0)),
                                Event::HintText(hints.clone()),
                                Event::InputReceived,
                                Event::InputReceived,
                                Event::HintText(hints),
                                Event::HintText(BTreeMap::new()),
                                Event::Timer(FractionalSeconds::new(5.0)),
                                Event::Timer(FractionalSeconds::new(5.0)),
                            ] {
                                replay.event(event);
                                for cols in [20, 40, 60, 80, 120] {
                                    replay.render(1, cols);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn tab_bar_rust_plugin_matches_recorded_startup_duplicates_and_cached_keybinds() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "tab_bar_wasm_deno_startup_duplicates_and_cached_keybinds",
    );
    let mut replay = Replay::new("host", false);
    for event in [
        Event::ModeUpdate(ModeInfo::default()),
        Event::InitialKeybinds(vec![]),
        Event::TabUpdate(vec![]),
        Event::ActivePaneScroll(Some((5, 10))),
        Event::Mouse(Mouse::ScrollUp(1)),
        Event::Mouse(Mouse::ScrollDown(1)),
    ] {
        replay.event(event);
    }
    let mut tabs = tabs(&["main"], 0);
    tabs[0].active_swap_layout_name = Some("vertical".into());
    replay.event(Event::TabUpdate(tabs.clone()));
    replay.event(Event::TabUpdate(tabs));
    let mut info = shipped(InputMode::Normal);
    replay.event(Event::InitialKeybinds(info.keybinds.clone()));
    info.keybinds.clear();
    replay.event(Event::ModeUpdate(info.clone()));
    replay.event(Event::ModeUpdate(info.clone()));
    widths(&mut replay);
    for keys in [
        vec![],
        vec![
            (
                KeyWithModifier::new(BareKey::Char('界')).with_alt_modifier(),
                vec![Action::PreviousSwapLayout],
            ),
            (
                KeyWithModifier::new(BareKey::Char('x')).with_alt_modifier(),
                vec![Action::NextSwapLayout],
            ),
            (
                KeyWithModifier::new(BareKey::Left).with_ctrl_modifier(),
                vec![Action::PreviousSwapLayout],
            ),
        ],
    ] {
        info.keybinds = vec![(InputMode::Normal, keys)];
        replay.event(Event::ModeUpdate(info.clone()));
        widths(&mut replay);
        replay.event(Event::InitialKeybinds(vec![]));
    }
    replay.event(Event::TabUpdate(vec![])); // No active tab retains the last valid state.
    replay.render(1, 80);
}
