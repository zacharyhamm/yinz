//! Replay the original tab bar recordings against the Rust plugin. They predate tab groups, so
//! they cover a single row, and they used a 40-column name cap.
//!
//! The recorded plugin let a row overrun a narrow pane, and hid tabs without a marker when its markers
//! did not all fit. The Rust plugin fits every row and keeps a marker, so those frames differ. See [`Replay::exempts`].
use super::{
    bar_parity::{rgb_theme, shipped, NOW},
    reference_trace::Trace,
    runtime_parity::{assert_same_cells, cells},
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, ops::Range};
use yinz_builtins::tab_bar::TabBar;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    v1, Actor, TypedReply,
};
use yinz_terminal::panes::terminal_character::TerminalCharacter;
use yinz_types::{
    data::{
        ClientId, Event, EventType, InputMode, KeybindsVec, ModeInfo, Mouse, PluginCommand,
        StyledText, TabInfo,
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

/// What the replay exempts from the exact comparison.
#[derive(Debug, Default, Eq, PartialEq)]
struct Exempt {
    /// Frames whose recorded row overran the pane.
    overran: usize,
    /// Other frames where the order in which the Rust plugin gives up space changed what fits.
    reordered: usize,
    /// Other frames where the recorded row hid tabs without a marker and the Rust plugin does not.
    unmarked: usize,
    /// Hovers and clicks on those frames, whose targets are elsewhere now.
    pointer_events: usize,
    /// Hovers and clicks on the host name in the other frames. The recorded plugin had no target there.
    host_name_events: usize,
}

struct Replay {
    recording: Trace,
    plugin: Harness<TabBar>,
    hostname: String,
    mode: ModeInfo,
    tabs: Vec<TabInfo>,
    last_frame_exempt: bool,
    /// The columns of the host name in the last frame, if that shows all of it.
    host_name: Range<usize>,
    exempt: Exempt,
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
            tabs: vec![],
            last_frame_exempt: false,
            host_name: 0..0,
            exempt: Exempt::default(),
            _root: root,
        };
        replay.recorded(json!(["load"]));
        let done = replay.plugin.load(CLIENT, configuration, false).unwrap();
        assert!(done.loaded, "{done:?}");
        replay.plugin.verify_script().unwrap();
        replay
    }

    fn advance(&mut self, input: Value) -> Value {
        // The recordings share the status bar's clock and time zone.
        let (result, _) = self.recording.replay(json!([input, NOW, 19_800]), |_| {
            panic!("bar recordings have no host calls")
        });
        result
    }

    /// Returns the recorded result, and scripts the recorded commands, in order, as the only
    /// ones the plugin may send.
    fn recorded(&mut self, input: Value) -> Value {
        let mut result = self.advance(input);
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
        if let Event::TabUpdate(tabs) = &event
            && tabs.iter().any(|tab| tab.active)
        {
            self.tabs = tabs.clone();
        }
        if self.last_frame_exempt
            && matches!(event, Event::Mouse(Mouse::Hover(..) | Mouse::LeftClick(..)))
        {
            self.advance(json!(["update", event]));
            self.exempt.pointer_events += 1;
            return;
        }
        if let Event::Mouse(Mouse::Hover(0, col) | Mouse::LeftClick(0, col)) = &event
            && self.host_name.contains(col)
        {
            let recorded = self.advance(json!(["update", event]));
            assert_eq!(recorded["commands"], json!([]), "{event:?}");
            self.exempt.host_name_events += 1;
            return;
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
        let recorded = recorded.as_str().unwrap();
        let (rows, cols) = (rows.max(1), cols.max(1));
        let what = format!("{:?} {rows}x{cols}", self.mode.mode);
        self.last_frame_exempt = self.exempts(recorded, &frame, rows, cols);
        self.host_name = 0..self.host_name_columns(&frame, cols);
        if self.last_frame_exempt {
            assert!(fits(&frame, rows, cols, &self.mode), "{what}: {frame}");
            return;
        }
        let drawn = |frame: &str| cells(frame, rows, cols, &self.mode);
        assert_same_cells(&drawn(recorded), &drawn(&frame), &what);
    }

    /// Whether the Rust plugin has to draw this frame differently: the recorded row overran the
    /// pane, the order in which the Rust plugin gives up space changed what fits, or only the Rust
    /// plugin had an overflow marker, or every tab, where the recorded row hid tabs without one.
    fn exempts(&mut self, recorded: &str, drawn: &str, rows: usize, cols: usize) -> bool {
        let overran = !fits(recorded, rows, cols, &self.mode);
        // The recorded row fills the last column, which the Rust plugin always keeps free.
        let filled = || cols == 1 || !fits(recorded, rows, cols - 1, &self.mode);
        // The recorded plugin fitted names by their text width, but a joined emoji fills more
        // columns. At this width it leaves no room for the next tab beside the overflow marker.
        let emoji = cols == 168
            && self.mode.capabilities.arrow_fonts
            && self.tabs.iter().any(|tab| tab.name.contains('\u{200d}'))
            && self.tabs.first().is_some_and(|tab| !tab.active);
        let reordered = !overran && (filled() || emoji);
        let unmarked = !overran
            && !reordered
            && self.hides_tabs_without_a_marker(recorded, cols)
            && !self.hides_tabs_without_a_marker(drawn, cols);
        self.exempt.overran += usize::from(overran);
        self.exempt.reordered += usize::from(reordered);
        self.exempt.unmarked += usize::from(unmarked);
        overran || reordered || unmarked
    }

    /// How many columns a frame starts with for the host name, or none if that is not whole.
    fn host_name_columns(&self, frame: &str, cols: usize) -> usize {
        let name = if self.hostname.is_empty() {
            "Yinz"
        } else {
            &self.hostname
        };
        let label = format!(" {name} ");
        let drawn = cells(frame, 1, cols, &self.mode);
        let length = label.chars().count();
        let start = drawn[0].iter().take(length);
        if start.clone().map(|cell| cell.character).eq(label.chars()) {
            start.map(TerminalCharacter::width).sum()
        } else {
            0
        }
    }

    /// Whether a row leaves out a tab and has no overflow marker. The recorded plugin drew either
    /// every marker it needed or none.
    fn hides_tabs_without_a_marker(&self, frame: &str, cols: usize) -> bool {
        let drawn = cells(frame, 1, cols, &self.mode);
        let text = |cells: &[TerminalCharacter]| -> String {
            cells.iter().map(|cell| cell.character).collect()
        };
        let row = text(&drawn[0]);
        // Every name that the recorded plugin shortened kept at least its first three characters.
        let hidden = |tab: &TabInfo| {
            let start: String = tab.name.chars().take(3).collect();
            !row.contains(text(&cells(&start, 1, 6, &self.mode)[0]).trim_end())
        };
        !row.contains(['←', '→']) && self.tabs.iter().any(hidden)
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
    assert_eq!(
        replay.exempt,
        Exempt {
            overran: 658,
            reordered: 49,
            unmarked: 321,
            pointer_events: 0,
            host_name_events: 0,
        }
    );
}

fn start(hostname: &str) -> Harness<TabBar> {
    let mut bar = Harness::start(TabBar::default(), parent()).unwrap();
    let ids = json!({"plugin_id": 0, "yinz_pid": 1, "initial_cwd": "/", "client_id": 0,
        "hostname": hostname, "host_id": "test"});
    bar.expect_raw(json!("GetPluginIds"), Ok(ids));
    let events = [
        EventType::TabUpdate,
        EventType::ModeUpdate,
        EventType::Mouse,
        EventType::InitialKeybinds,
        EventType::ActivePaneScroll,
        EventType::HintText,
        EventType::Timer,
        EventType::InputReceived,
    ];
    for command in [
        PluginCommand::SetSelectable(false),
        PluginCommand::Subscribe(events.into()),
    ] {
        bar.expect(command, TypedReply::Unit(())).unwrap();
    }
    assert!(bar.load(CLIENT, BTreeMap::new(), false).unwrap().loaded);
    bar
}

/// Draws one- and two-row bars through the terminal at every narrow width. No row may wrap, the
/// active tab and group stay readable down to the width of their first character, and hidden tabs
/// and groups have a marker wherever one fits.
#[test]
fn tab_bar_rows_never_wrap_and_keep_the_active_tab_and_markers_at_any_width() {
    draws_at_any_width("");
}

#[test]
fn tab_bar_rows_keep_a_fullscreen_tab_and_markers_at_any_width() {
    draws_at_any_width(" (FULLSCREEN)");
}

#[test]
fn tab_bar_rows_keep_a_synced_tab_and_markers_at_any_width() {
    draws_at_any_width(" (SYNC)");
}

/// `state` is what the active tab shows after its name.
fn draws_at_any_width(state: &str) {
    let plain = ["zeus", "main", "work", "edit"];
    let long = [
        "build-server-17.example.com",
        "payments-api-refactor",
        "infrastructure",
        "deploy-staging-and-production",
    ];
    let wide = [
        "日本語ホスト",
        "長いセッション名",
        "工程グループ",
        "界界界界界界界界",
    ];
    let emoji = [
        "👩\u{200d}💻",
        JOINED_EMOJI,
        "👩\u{200d}💻👩\u{200d}💻",
        JOINED_EMOJI,
    ];
    let names = [plain, long, wide, emoji];
    // Every host name with every kind of tab name, and the session and group names in step.
    for (host, other) in (0..16).map(|index| (index / 4, index % 4)) {
        let mut bar = start(names[host][0]);
        let [_, session, group, tab] = names[other];
        for (simple, flags) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut mode = shipped(InputMode::Normal);
            mode.capabilities.arrow_fonts = simple;
            mode.session_name = Some(session.into());
            if flags {
                mode.host_fullscreen = Some(true);
                mode.session_ancestry = vec![session.into()];
            }
            bar.update(CLIENT, Event::ModeUpdate(mode.clone())).unwrap();
            for rows in [1, 2] {
                let mut tabs = tabs(&["first", tab, "last", "other"], 1);
                tabs[1].active_swap_layout_name = Some(tab.into());
                tabs[1].is_fullscreen_active = state == " (FULLSCREEN)";
                tabs[1].is_sync_panes_active = state == " (SYNC)";
                if flags {
                    tabs[1].has_bell_notification = true;
                    tabs[1].other_focused_clients = (2..12).map(ClientId::new).collect();
                }
                // Only several groups take a second row.
                for tab in &mut tabs {
                    let away = rows == 2 && tab.name == "other";
                    let (id, name) = if away { (2, "away") } else { (1, group) };
                    let name = name.into();
                    tab.group = Some(TabGroupInfo { id, name });
                }
                bar.update(CLIENT, Event::TabUpdate(tabs)).unwrap();
                for cols in 1..=80 {
                    let done = bar.render(CLIENT, rows, cols).unwrap();
                    let Ok(v1::Value::Frame(frame)) = done.value else {
                        panic!("missing frame: {done:?}")
                    };
                    assert_eq!(frame.contains("\r\n"), rows == 2);
                    let drawn = cells(&frame, rows, cols, &mode);
                    let text: Vec<String> = drawn
                        .iter()
                        .map(|row| row.iter().map(|cell| cell.character).collect())
                        .collect();
                    let what = format!("{rows}x{cols} {simple} {flags}{state}: {text:?}");
                    assert!(fits(&frame, rows, cols, &mode), "{what}");
                    // An arrow, a space, the character and the free last column.
                    let first = |name: &str| name.chars().next().unwrap();
                    if cols >= 4 + usize::from(!simple) {
                        // Only the active tile starts with a space and this character.
                        let name = format!(" {}", first(tab));
                        assert!(text[rows - 1].contains(&name), "{what}");
                        assert!(rows == 1 || text[0].contains(first(group)), "{what}");
                    }
                    // Each tile has two spaces and its arrows. A marker also has an arrow, a plus, a
                    // space and a count, and the shortest active name has three columns. Its flags
                    // are its state, " [!]" and a block in brackets for each other client.
                    let edges = if simple { 0 } else { 2 };
                    let marker = 6 + edges;
                    let active = 5 + edges;
                    let flags = state.len() + if flags { 4 + 12 } else { 0 };
                    let marked = |row: &str| row.contains(['←', '→']);
                    let hides =
                        |row: &str, names: &[&str]| names.iter().any(|name| !row.contains(name));
                    let tabs = &text[rows - 1];
                    let names: &[&str] = if rows == 1 {
                        &["first", "last", "other"]
                    } else {
                        &["first", "last"]
                    };
                    if hides(tabs, names) && cols > marker + active + flags {
                        assert!(marked(tabs), "{what}");
                    }
                    if rows == 2 && hides(&text[0], &["away"]) && cols > marker + active {
                        assert!(marked(&text[0]), "{what}");
                    }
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
    assert_eq!(replay.exempt, Exempt::default());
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
    assert_eq!(
        replay.exempt,
        Exempt {
            overran: 1055,
            reordered: 25,
            unmarked: 366,
            pointer_events: 0,
            host_name_events: 0,
        }
    );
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
    assert_eq!(
        replay.exempt,
        Exempt {
            overran: 114,
            reordered: 0,
            unmarked: 669,
            pointer_events: 2214,
            host_name_events: 2106,
        }
    );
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
        assert_eq!(
            replay.exempt,
            Exempt {
                overran: 336,
                reordered: 0,
                // Without the swap layout, its place goes to the scroll position, which fits more often.
                unmarked: if hidden { 936 } else { 708 },
                pointer_events: 0,
                host_name_events: 0,
            }
        );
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
    assert_eq!(
        replay.exempt,
        Exempt {
            overran: 36,
            reordered: 3,
            unmarked: 0,
            pointer_events: 0,
            host_name_events: 0,
        }
    );
}

fn swap_keybinds() -> KeybindsVec {
    let keys = [
        ('[', Action::PreviousSwapLayout),
        (']', Action::NextSwapLayout),
    ]
    .map(|(key, action)| {
        let key = KeyWithModifier::new(BareKey::Char(key)).with_alt_modifier();
        (key, vec![action])
    });
    vec![(InputMode::Normal, keys.to_vec())]
}

#[test]
fn cutout_keeps_unicode_tiles_out_of_the_gap_in_every_row() {
    let mut bar = start("界");
    let keybinds = swap_keybinds();
    // With a session name and a swap layout, the ends have two lines beside several rows.
    for (simple, ends) in [(true, false), (true, true), (false, false), (false, true)] {
        for (groups, rows, height) in [
            (false, 1, 1),
            (true, 2, 1),
            (false, 2, 2),
            (true, 2, 2),
            (false, 3, 3),
            (true, 3, 3),
        ] {
            let mut tabs = tabs(&["界", JOINED_EMOJI, "last"], 1);
            if ends {
                tabs[1].active_swap_layout_name = Some("界 layout".into());
            }
            if groups {
                for (i, tab) in tabs.iter_mut().enumerate() {
                    tab.group = Some(TabGroupInfo {
                        id: i as u32,
                        name: tab.name.clone(),
                    });
                }
            }
            bar.update(CLIENT, Event::TabUpdate(tabs)).unwrap();
            for cols in 1..=120 {
                let mut mode = ModeInfo::default();
                mode.capabilities.arrow_fonts = simple;
                if ends {
                    mode.session_name = Some(JOINED_EMOJI.into());
                    mode.keybinds = keybinds.clone();
                }
                let start = cols / 3;
                let end = start + 13;
                mode.top_cutout = Some(yinz_types::data::CutoutColumns {
                    start,
                    end,
                    rows: height,
                });
                bar.update(CLIENT, Event::ModeUpdate(mode.clone())).unwrap();
                let done = bar.render(CLIENT, rows, cols).unwrap();
                let Ok(v1::Value::Frame(frame)) = done.value else {
                    panic!("missing frame: {done:?}")
                };
                assert!(fits(&frame, rows, cols, &mode), "{rows}x{cols}: {frame:?}");
                let drawn = cells(&frame, rows, cols, &mode);
                assert!(
                    drawn.iter().take(height).all(|row| {
                        row.iter()
                            .flat_map(|cell| std::iter::repeat_n(cell.character, cell.width()))
                            .take(end)
                            .skip(start)
                            .all(|ch| ch == ' ')
                    }),
                    "{rows}x{cols}: {frame:?}"
                );
            }
        }
    }
    bar.verify().unwrap();
}

/// The keys of a swap layout can end the row above the one that starts with the host name.
#[test]
fn cutout_swap_layout_keys_leave_the_host_name_its_style() {
    let mut bar = start("zeus");
    for height in 2..=5 {
        for dimmed in [None, Some(true)] {
            let mut mode = ModeInfo {
                keybinds: swap_keybinds(),
                session_dimmed: dimmed,
                ..Default::default()
            };
            mode.top_cutout = Some(yinz_types::data::CutoutColumns {
                start: 40,
                end: 56,
                rows: height,
            });
            bar.update(CLIENT, Event::ModeUpdate(mode.clone())).unwrap();
            let [without, with] = [None, Some("base".to_owned())].map(|layout| {
                let mut tabs = tabs(&["A"], 0);
                tabs[0].active_swap_layout_name.clone_from(&layout);
                bar.update(CLIENT, Event::TabUpdate(tabs)).unwrap();
                let done = bar.render(CLIENT, height, 100).unwrap();
                let Ok(v1::Value::Frame(frame)) = done.value else {
                    panic!("missing frame: {done:?}")
                };
                let drawn = cells(&frame, height, 100, &mode);
                let text = |row: &[TerminalCharacter]| -> String {
                    row.iter().map(|cell| cell.character).collect()
                };
                let has_keys = drawn.iter().any(|row| text(row).contains("Alt <[]>"));
                assert_eq!(has_keys, layout.is_some(), "{frame:?}");
                let host = drawn.iter().find(|row| text(row).starts_with(" zeus "));
                vec![host.unwrap()[..6].to_vec()]
            });
            assert_same_cells(&without, &with, "the host name keeps its style");
        }
    }
    bar.verify().unwrap();
}

/// So can a hint, which is in the middle of the bar.
#[test]
fn cutout_hint_leaves_the_host_name_its_style() {
    let mut bar = start("zeus");
    let mut tabs = tabs(&["A", "B"], 0);
    for (id, tab) in tabs.iter_mut().enumerate() {
        tab.group = Some(TabGroupInfo {
            id: id as u32,
            name: "work".into(),
        });
    }
    bar.update(CLIENT, Event::TabUpdate(tabs)).unwrap();
    for height in 2..=5 {
        for dimmed in [None, Some(true)] {
            let mut mode = ModeInfo {
                session_name: Some("s".into()),
                session_dimmed: dimmed,
                ..Default::default()
            };
            mode.top_cutout = Some(yinz_types::data::CutoutColumns {
                start: 40,
                end: 56,
                rows: height,
            });
            bar.update(CLIENT, Event::ModeUpdate(mode.clone())).unwrap();
            let [without, with] = [false, true].map(|hinted| {
                let hint = StyledText {
                    text: "hint".into(),
                    ..Default::default()
                };
                let hints = if hinted {
                    bar.expect(
                        PluginCommand::SetTimeout(FractionalSeconds::new(5.0)),
                        TypedReply::Unit(()),
                    )
                    .unwrap();
                    BTreeMap::from([(4, hint)])
                } else {
                    BTreeMap::new()
                };
                bar.update(CLIENT, Event::HintText(hints)).unwrap();
                let done = bar.render(CLIENT, height, 100).unwrap();
                let Ok(v1::Value::Frame(frame)) = done.value else {
                    panic!("missing frame: {done:?}")
                };
                let drawn = cells(&frame, height, 100, &mode);
                let text = |row: &[TerminalCharacter]| -> String {
                    row.iter().map(|cell| cell.character).collect()
                };
                let middle = &drawn[(height - 1) / 2];
                assert_eq!(text(middle).contains("hint"), hinted, "{frame:?}");
                let host = drawn.iter().find(|row| text(row).starts_with(" zeus "));
                vec![host.unwrap()[..6].to_vec()]
            });
            assert_same_cells(&without, &with, "the host name keeps its style");
        }
    }
    bar.verify().unwrap();
}

#[test]
fn cutout_and_plain_swap_ribbons_fit_when_client_and_grid_arrows_differ() {
    let mut bar = start("host");
    let mut tabs = tabs(&["A"], 0);
    tabs[0].active_swap_layout_name = Some("base".into());
    bar.update(CLIENT, Event::TabUpdate(tabs)).unwrap();
    for arrows in [true, false] {
        for end in [90, 99] {
            let mut mode = ModeInfo::default();
            mode.update_arrow_fonts(arrows);
            mode.top_cutout = (end == 90).then_some(yinz_types::data::CutoutColumns {
                start: 90,
                end: 99,
                rows: 1,
            });
            bar.update(CLIENT, Event::ModeUpdate(mode.clone())).unwrap();
            let done = bar.render(CLIENT, 1, 100).unwrap();
            let Ok(v1::Value::Frame(frame)) = done.value else {
                panic!("missing frame: {done:?}")
            };
            use yinz_panes::{
                pane::{Pane, PluginPaneControl},
                panes::{PaneEnvironment, PluginPane},
            };
            use yinz_runtime::channels::{unbounded, SenderWithContext};
            use yinz_types::pane_size::{Dimension, PaneGeom};

            let client = ClientId::new(1);
            let draw = |cols| {
                let mut pane = PluginPane::new(
                    yinz_types::internal_ids::PluginId::new(1),
                    PaneGeom {
                        rows: Dimension::fixed(1),
                        cols: Dimension::fixed(cols),
                        ..Default::default()
                    },
                    SenderWithContext::new(unbounded().0),
                    String::new(),
                    String::new(),
                    vec![],
                    mode.style,
                    None,
                    &PaneEnvironment {
                        arrow_fonts: !arrows,
                        ..Default::default()
                    },
                );
                pane.handle_plugin_frame(client, frame.as_bytes().to_vec(), Some(arrows));
                let chunks = pane.render(Some(client)).unwrap().unwrap().0;
                chunks
                    .into_iter()
                    .flat_map(|chunk| chunk.terminal_characters)
                    .collect::<Vec<_>>()
            };
            let drawn = [draw(100)];
            let wide = draw(1000);
            assert_eq!(drawn[0].len(), 100);
            assert_same_cells(&[wide[..100].to_vec()], &drawn, "swap layout must not wrap");
            let row: String = drawn[0].iter().map(|cell| cell.character).collect();
            let ribbon = if arrows { " BASE " } else { " BASE " };
            assert!(
                row.ends_with(&format!("{ribbon}{}", " ".repeat(100 - end))),
                "{row:?}"
            );
        }
    }
    bar.verify().unwrap();
}
