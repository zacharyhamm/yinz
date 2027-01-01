use super::bar_parity::{rgb_theme, shipped, NOW};
use serde_json::json;
use std::collections::BTreeMap;
use yinz_types::data::Event;
use yinz_types::{
    agent::{AgentInfo, AgentSource, AgentState},
    data::{
        CopyDestination, InputMode, ModeInfo, Mouse, PaneInfo, PaneInfoProcess, PaneManifest,
        TabInfo,
    },
    input::actions::Action,
    keys::KeyModifier,
};

fn visual_parity(classic: bool, rows: usize) {
    use strum::IntoEnumIterator;
    {
        let mut pair = Replay::new(classic);
        pair.event(Event::TabUpdate(vec![TabInfo {
            active: true,
            active_swap_layout_name: Some("vertical".into()),
            selectable_tiled_panes_count: 3,
            ..Default::default()
        }]));
        for mode in InputMode::iter() {
            for simple in [false, true] {
                let mut info = shipped(mode);
                info.capabilities.arrow_fonts = simple;
                pair.event(Event::ModeUpdate(info));
                {
                    for cols in [
                        0, 1, 4, 5, 15, 29, 40, 59, 60, 79, 80, 99, 100, 119, 120, 121, 150, 200,
                        400,
                    ] {
                        pair.render(rows, cols);
                    }
                }
            }
        }
    }
}

#[test]
fn status_bar_wasm_deno_one_line_visual_parity() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "status_bar_wasm_deno_one_line_visual_parity",
    );
    visual_parity(false, 1);
}
#[test]
fn status_bar_wasm_deno_classic_one_line_visual_parity() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "status_bar_wasm_deno_classic_one_line_visual_parity",
    );
    visual_parity(true, 1);
}
#[test]
fn status_bar_wasm_deno_two_line_visual_parity() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "status_bar_wasm_deno_two_line_visual_parity",
    );
    visual_parity(false, 2);
}

#[test]
fn quit_hint_tracks_configured_bindings_without_a_command_palette_hint_in_both_bars() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "quit_hint_tracks_configured_bindings_without_a_command_palette_hint_in_both_bars",
    );
    for (classic, rows) in [(false, 1), (true, 1), (false, 2), (true, 2)] {
        let mut pair = Replay::new(classic);
        let mut info = shipped(InputMode::Normal);
        for expected in [Some("q"), Some("x"), None] {
            if expected != Some("q") {
                for (mode, binds) in &mut info.keybinds {
                    if *mode == InputMode::Normal {
                        binds.retain(|(_, actions)| !actions.contains(&Action::Quit));
                        if expected.is_some() {
                            binds.push(("Ctrl x".parse().unwrap(), vec![Action::Quit]));
                        }
                    }
                }
            }
            pair.event(Event::ModeUpdate(info.clone()));
            for cols in [40, 80, 120, 200] {
                let text = pair.render(rows, cols);
                assert!(!text.contains("Do"), "{text}");
                if cols >= 120 {
                    assert!(text.contains("PANE") && text.contains("AGENT"), "{text}");
                    if let Some(key) = expected {
                        assert!(text.contains(&format!("<{key}> QUIT")), "{text}");
                        assert!(
                            text.find("SESS").unwrap() < text.find("QUIT").unwrap(),
                            "{text}"
                        );
                    } else {
                        assert!(!text.contains("QUIT"), "{text}");
                    }
                }
            }
        }
    }
}

#[test]
fn status_bar_wasm_plugin_events_and_timing_parity() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "status_bar_wasm_deno_events_and_timing_parity",
    );
    let mut pair = Replay::new(false);
    pair.event(Event::InitialKeybinds(shipped(InputMode::Normal).keybinds));
    pair.event(Event::ModeUpdate(ModeInfo::default()));
    pair.event(Event::TabUpdate(vec![TabInfo {
        active: true,
        selectable_tiled_panes_count: 2,
        ..Default::default()
    }]));
    pair.render(1, 500);
    for event in [
        Event::CopyToClipboard(CopyDestination::System),
        Event::CopyToClipboard(CopyDestination::System),
        Event::CopyToClipboard(CopyDestination::Primary),
        Event::CopyToClipboard(CopyDestination::Command),
        Event::InputReceived,
        Event::InputReceived,
        Event::SystemClipboardFailure,
        Event::InputReceived,
    ] {
        pair.event(event);
        pair.render(1, 500);
    }
    for (modifiers, is_live) in [
        (vec![KeyModifier::Alt], false),
        (vec![KeyModifier::Alt], true),
        (vec![KeyModifier::Alt], false),
        (vec![], false),
        (vec![], true),
    ] {
        pair.event(Event::ModifiersHeld {
            modifiers: modifiers.into_iter().collect(),
            is_live,
        });
        pair.render(1, 500);
    }
    pair.event(Event::Mouse(Mouse::Hover(0, 0)));
    let text = pair.render(1, 500);
    for label in ["New Pane", "Floating"] {
        let col = text
            .chars()
            .collect::<Vec<_>>()
            .windows(label.chars().count())
            .position(|s| s.iter().collect::<String>() == label)
            .unwrap_or_else(|| panic!("missing {label}: {text}"));
        pair.event(Event::Mouse(Mouse::Hover(0, col)));
        pair.render(1, 500);
        pair.event(Event::Mouse(Mouse::LeftClick(0, col)));
        pair.render(1, 500);
    }
    pair.event(Event::Mouse(Mouse::Hover(0, u16::MAX as usize)));
    pair.render(1, 500);
    let mut clock = NOW;
    for state in [
        AgentState::Busy,
        AgentState::Waiting,
        AgentState::Idle,
        AgentState::Exited,
    ] {
        let pane = PaneInfo {
            process: PaneInfoProcess {
                agent: Some(AgentInfo {
                    state,
                    wait_reason: None,
                    wait_needs_a_person: true,
                    kind: "codex".into(),
                    source: AgentSource::Reported,
                    detail: None,
                    waiting_on: None,
                    cwd: None,
                    session_id: None,
                    run_id: None,
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        pair.event(Event::PaneUpdate(PaneManifest {
            panes: [(yinz_types::internal_ids::TabPosition::new(0), vec![pane])]
                .into_iter()
                .collect(),
        }));
        for _ in 0..9 {
            clock += 125;
            pair.at(clock);
            pair.render(1, 500);
        }
    }
    pair.event(Event::ModifiersHeld {
        modifiers: [KeyModifier::Alt].into_iter().collect(),
        is_live: false,
    });
    // The minute timer remains armed when the inferred Alt timeout arrives late.
    pair.tick(clock + 4000, None);
    pair.render(1, 500);
    pair.set_offset(-18_000);
    pair.at((pair.now.get() / 3_600_000 + 1) * 3_600_000);
    pair.render(1, 500);
    pair.render(2, 80);
    pair.render(1, 80);
    pair.event(Event::Mouse(Mouse::Hover(0, 0)));
    let deadline = pair.now.get() + 30_000;
    pair.tick(deadline - 1, Some(1));
    pair.render(1, 500);
    pair.tick(deadline, None);
    pair.render(1, 500);
    let midnight = (NOW / 86_400_000 + 2) * 86_400_000 + 18_000_000;
    pair.at(midnight - 1);
    pair.render(1, 500);
    pair.at(midnight);
    pair.render(1, 500);
}

#[test]
fn status_bar_wasm_deno_locked_base_rgb_and_missing_bindings() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "status_bar_wasm_deno_locked_base_rgb_and_missing_bindings",
    );
    use strum::IntoEnumIterator;
    let mut pair = Replay::new(false);
    pair.event(Event::TabUpdate(vec![TabInfo {
        active: true,
        ..Default::default()
    }]));
    for missing in [false, true] {
        for mode in InputMode::iter() {
            let mut info = shipped(mode);
            info.base_mode = Some(InputMode::Locked);
            if missing {
                for (_, bindings) in &mut info.keybinds {
                    bindings.clear();
                }
            }
            rgb_theme(&mut info);
            pair.event(Event::ModeUpdate(info));
            for rows in [1, 2] {
                for cols in [5, 30, 80, 120, 200, 400] {
                    pair.render(rows, cols);
                }
            }
        }
    }
}

#[test]
fn status_bar_wasm_deno_custom_bindings_unicode_and_reconfiguration() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "status_bar_wasm_deno_custom_bindings_unicode_and_reconfiguration",
    );
    use strum::IntoEnumIterator;
    let config = yinz_config::config::Config::from_kdl(
        r#"
        keybinds clear-defaults=true {
            shared {
                bind "Ctrl Alt 界" { SwitchToMode "Pane"; }
                bind "Alt 🦀" { SwitchToMode "Tab"; }
                bind "Super F12" { SwitchToMode "Session"; }
                bind "Ctrl Shift a" { SwitchToMode "Agent"; }
                bind "Ctrl g" { SwitchToMode "Locked"; }
                bind "Enter" "Esc" { SwitchToMode "Normal"; }
            }
            pane {
                bind "Ctrl n" "N" "Alt n" "F2" { NewPane; SwitchToMode "Normal"; }
                bind "Ctrl Shift h" { MoveFocus "Left"; }
                bind "Ctrl Shift l" { MoveFocus "Right"; }
                bind "x" { CloseFocus; }
                bind "Alt x" { CloseFocus; SwitchToMode "Normal"; }
                bind "Alt z" { NewPane "Left"; }
            }
            normal {
                bind "Alt 界" { NewPane; }
                bind "Alt 🦀" { ToggleFloatingPanes; }
                bind "Shift +" { Resize "Increase"; }
                bind "Ctrl -" { Resize "Decrease"; }
            }
            resize {
                bind "Ctrl 界" { Resize "Increase Left"; }
                bind "Ctrl 🦀" { Resize "Increase Right"; }
            }
            tab {
                bind "h" "Left" "Up" { GoToPreviousTab; SwitchToMode "Normal"; }
                bind "l" "Right" "Down" { GoToNextTab; SwitchToMode "Normal"; }
            }
            session {
                bind "Ctrl q" { LaunchOrFocusPlugin "unrelated"; }
                bind "Ctrl a" { LaunchPlugin "session-manager"; SwitchToMode "Normal"; }
                bind "c" { LaunchOrFocusPlugin "configuration"; }
                bind "d" { LaunchOrFocusPlugin "yinz:layout-manager"; }
                bind "e" { LaunchOrFocusPlugin "plugin-manager"; }
            }
            agent {
                bind "n" { LaunchOrFocusPlugin "new-agent"; }
                bind "d" { LaunchOrFocusPlugin "duplicate-agent"; }
                bind "f" { LaunchOrFocusPlugin "fork-agent"; }
                bind "a" { LaunchOrFocusPlugin "agents"; }
                bind "c" { LaunchOrFocusPlugin "agents"; }
            }
        }
    "#,
        None,
    )
    .unwrap();
    let mut pair = Replay::new(false);
    pair.event(Event::TabUpdate(vec![TabInfo {
        active: true,
        selectable_tiled_panes_count: 2,
        ..Default::default()
    }]));
    let mut bindings = config.keybinds.to_keybinds_vec();
    // KDL bindings live in maps; give the recordings and SDK a stable fixture order.
    bindings.sort_by_key(|(mode, _)| serde_json::to_string(mode).unwrap());
    for (_, keys) in &mut bindings {
        keys.sort_by_key(|(key, _)| serde_json::to_string(key).unwrap());
    }
    pair.event(Event::InitialKeybinds(bindings));
    for mode in InputMode::iter() {
        let mut info = ModeInfo {
            mode,
            ..Default::default()
        };
        rgb_theme(&mut info);
        pair.event(Event::ModeUpdate(info));
        for rows in [1, 2] {
            for cols in [1, 25, 60, 100, 160, 300] {
                pair.render(rows, cols);
            }
        }
    }
    // Rust key equality treats ASCII capitals as Shift plus the lowercase key.
    for (i, spelling) in ["N", "Shift n"].into_iter().enumerate() {
        pair.event(Event::ModeUpdate(ModeInfo {
            keybinds: vec![(
                InputMode::Normal,
                vec![(
                    spelling.parse().unwrap(),
                    vec![Action::SwitchToMode {
                        input_mode: InputMode::Pane,
                    }],
                )],
            )],
            ..Default::default()
        }));
        pair.render(1, 80 + i); // Resize invalidates Deno's unchanged-frame cache.
    }
    pair.event(Event::InitialKeybinds(shipped(InputMode::Normal).keybinds));
    pair.event(Event::ModeUpdate(ModeInfo::default()));
    pair.render(1, 500);
    pair.event(Event::ModifiersHeld {
        modifiers: [KeyModifier::Alt].into_iter().collect(),
        is_live: true,
    });
    pair.render(1, 500);
}

#[test]
fn status_bar_wasm_deno_nested_fullscreen_floating_and_swap_layouts() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "status_bar_wasm_deno_nested_fullscreen_floating_and_swap_layouts",
    );
    let mut pair = Replay::new(false);
    for mode in [InputMode::Normal, InputMode::Locked, InputMode::Pane] {
        for (dimmed, ascended) in [(false, false), (true, false), (false, true)] {
            let mut info = shipped(mode);
            info.session_dimmed = Some(dimmed);
            info.session_ascended = Some(ascended);
            info.nested_ascend_keys = vec!["Ctrl Alt 界".parse().unwrap(), "Esc".parse().unwrap()];
            info.nested_descend_keys = vec!["Shift 🦀".parse().unwrap()];
            pair.event(Event::ModeUpdate(info));
            for (fullscreen, floating) in [(false, false), (true, false), (false, true)] {
                pair.event(Event::TabUpdate(vec![TabInfo {
                    active: true,
                    is_fullscreen_active: fullscreen,
                    are_floating_panes_visible: floating,
                    panes_to_hide: 3,
                    selectable_floating_panes_count: 2,
                    active_swap_layout_name: Some("vertical 界".into()),
                    is_swap_layout_dirty: floating,
                    ..Default::default()
                }]));
                for rows in [1, 2] {
                    for cols in [1, 15, 30, 80, 200, 400] {
                        pair.render(rows, cols);
                    }
                }
            }
        }
    }
    let mut info = shipped(InputMode::Normal);
    info.session_dimmed = Some(true);
    pair.event(Event::ModeUpdate(info)); // Unbound nested-session hint.
    pair.render(1, 80);
    pair.render(2, 80);
}

#[test]
fn status_bar_wasm_deno_all_cached_tips() {
    let _reference_trace =
        crate::plugin_tests::reference_trace::Scenario::new("status_bar_wasm_deno_all_cached_tips");
    let names = [
        "quicknav",
        "floating_panes_mouse",
        "send_mouse_clicks_to_terminal",
        "move_focus_hjkl_tab_switch",
        "yinz_setup_check",
        "use_mouse",
        "sync_tab",
        "edit_scrollbuffer",
        "compact_layout",
        "move_tabs",
    ];
    let mut pair = Replay::new(false);
    pair.event(Event::ModeUpdate(shipped(InputMode::Normal)));
    pair.event(Event::TabUpdate(vec![TabInfo {
        active: true,
        ..Default::default()
    }]));
    let cache = json!({"yinz_version":"test", "cached_data": names.iter().map(|name| ((*name).to_owned(), 21)).collect::<BTreeMap<_,_>>()});
    let configuration = BTreeMap::from([("classic".to_owned(), "false".to_owned())]);
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..128 {
        let chosen = pair.reload_tip(cache.clone(), &configuration);
        if seen.insert(chosen.clone()) {
            for cols in [20, 60, 80, 100, 120, 160, 200, 400] {
                pair.render(2, cols);
            }
        }
        if seen.len() == names.len() {
            break;
        }
    }
    assert_eq!(seen, names.into_iter().map(str::to_owned).collect());
}

#[test]
fn status_bar_wasm_deno_narrow_width_transitions() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "status_bar_wasm_deno_narrow_width_transitions",
    );
    let mut pair = Replay::new(false);
    pair.event(Event::TabUpdate(vec![TabInfo {
        active: true,
        ..Default::default()
    }]));
    for mode in [InputMode::Normal, InputMode::Pane] {
        pair.event(Event::ModeUpdate(shipped(mode)));
        for rows in [1, 2] {
            for cols in 0..=220 {
                pair.render(rows, cols);
            }
        }
    }
}

#[test]
fn status_bar_mixed_agents_remain_static() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "status_bar_wasm_deno_mixed_agents_and_animation_frames",
    );
    let mut pair = Replay::new(false);
    let agent = |state, wait_needs_a_person| PaneInfo {
        process: PaneInfoProcess {
            agent: Some(AgentInfo {
                state,
                wait_reason: None,
                wait_needs_a_person,
                kind: "codex".into(),
                source: AgentSource::Reported,
                detail: None,
                waiting_on: None,
                cwd: None,
                session_id: None,
                run_id: None,
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    for simple in [false, true] {
        let mut info = shipped(InputMode::Normal);
        info.capabilities.arrow_fonts = simple;
        pair.event(Event::ModeUpdate(info));
        let manifest = PaneManifest {
            panes: [(
                yinz_types::internal_ids::TabPosition::new(0),
                vec![
                    agent(AgentState::Busy, false),
                    agent(AgentState::Waiting, false),
                    agent(AgentState::Waiting, true),
                    agent(AgentState::Idle, false),
                    agent(AgentState::Exited, false),
                ],
            )]
            .into_iter()
            .collect(),
        };
        pair.event(Event::PaneUpdate(manifest.clone()));
        pair.event(Event::PaneUpdate(manifest));
        for _ in 0..9 {
            pair.at(pair.now.get() + 125);
            for cols in [4, 5, 10, 25, 60, 120, 150, 200, 300, 500] {
                let frame = pair.render(1, cols);
                if cols == 500 {
                    assert!(
                        frame.contains(if simple { "1w 2b 1i" } else { "◆1 ●2 ·1" }),
                        "{frame}"
                    );
                }
            }
        }
    }
}

#[test]
fn status_bar_wasm_deno_theme_colors_follow_mode_updates() {
    let _reference_trace = crate::plugin_tests::reference_trace::Scenario::new(
        "status_bar_wasm_deno_theme_colors_follow_mode_updates",
    );
    use yinz_terminal::panes::AnsiCode;
    use yinz_types::colors::PaletteColor;

    let mut pair = Replay::new(false);
    pair.event(Event::PaneUpdate(PaneManifest {
        panes: [(
            yinz_types::internal_ids::TabPosition::new(0),
            [AgentState::Waiting, AgentState::Busy, AgentState::Idle]
                .into_iter()
                .map(|state| PaneInfo {
                    process: PaneInfoProcess {
                        agent: Some(AgentInfo {
                            state,
                            wait_reason: None,
                            wait_needs_a_person: true,
                            kind: "codex".into(),
                            source: AgentSource::Reported,
                            detail: None,
                            waiting_on: None,
                            cwd: None,
                            session_id: None,
                            run_id: None,
                        }),
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .collect(),
        )]
        .into_iter()
        .collect(),
    }));
    // Change only the palette via ModeUpdate: existing counts and clock must repaint.
    for rgb in [false, true, false] {
        let mut info = shipped(InputMode::Normal);
        info.capabilities.arrow_fonts = false;
        if rgb {
            rgb_theme(&mut info);
            info.style.colors.exit_code_error.base = PaletteColor::Rgb((31, 32, 33));
        }
        let colors = info.style.colors;
        let text = colors.text_unselected;
        pair.event(Event::ModeUpdate(info.clone()));
        for phase in [0, 500] {
            pair.at(NOW / 60_000 * 60_000 + phase);
            for cols in [5, 30, 80, 120, 200, 500] {
                let cells = pair.render_cells(1, cols);
                let row = &cells[0];
                let plain: String = row.iter().map(|c| c.character).collect();
                let Some(start) = plain.chars().position(|c| c == '◆') else {
                    assert!(cols < 500, "agent counts must fit at {cols} columns");
                    continue;
                };
                let segments = [
                    ("◆1", colors.exit_code_error.base, false),
                    (" ", text.base, true),
                    ("●1", text.emphasis_2, false),
                    (" ", text.base, true),
                    ("·1", text.base, true),
                    ("   ", text.base, true),
                    ("18:49", text.emphasis_1, false),
                    ("  ", text.base, true),
                    ("Fri 5 Sep", text.base, true),
                ];
                // Narrow forms shed the date, then the clock, while preserving counts.
                let segment_count = if plain.contains("Fri 5 Sep") {
                    9
                } else if plain.contains("18:49") {
                    7
                } else {
                    5
                };
                assert!(cols < 500 || segment_count == 9);
                let mut at = start;
                for (label, foreground, dim) in segments.into_iter().take(segment_count) {
                    assert!(row[at..]
                        .iter()
                        .map(|c| c.character)
                        .collect::<String>()
                        .starts_with(label));
                    for cell in &row[at..at + label.chars().count()] {
                        assert_eq!(cell.styles.foreground, Some(foreground.into()));
                        assert_eq!(cell.styles.background, Some(text.background.into()));
                        assert_eq!(cell.styles.dim == Some(AnsiCode::On), dim);
                        assert_eq!(cell.styles.bold == Some(AnsiCode::On), !dim);
                    }
                    at += label.chars().count();
                }
            }
        }
        info.session_dimmed = Some(true);
        pair.event(Event::ModeUpdate(info));
        let dimmed = pair.render(1, 500);
        assert!(dimmed.contains("Ascend:"));
        assert!(!dimmed.contains('◆'));
    }
}

type StatusCells = Vec<yinz_terminal::panes::terminal_character::TerminalCharacter>;

fn status_row_cells(mode: &ModeInfo, row: &str, cols: usize) -> (StatusCells, bool) {
    use yinz_terminal::panes::grid::Grid;

    let mut grid = Grid::new(
        2,
        cols,
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        mode.style,
        false,
        !mode.capabilities.arrow_fonts,
        true,
        true,
        false,
    );
    let mut parser = vte::Parser::new();
    parser.advance(&mut grid, row.as_bytes());
    // A full row can leave the cursor one column past the edge.
    parser.advance(&mut grid, b"\r");
    let wrapped = grid.cursor_coordinates().unwrap().1 != 0;
    let mut lines = super::runtime_parity::without_buttons(grid.as_character_lines());
    (lines.remove(0), wrapped)
}

fn status_cell_text(cells: &StatusCells) -> String {
    cells.iter().map(|cell| cell.text()).collect()
}

fn check_status(
    state: &yinz_builtins::status_render::StatusSnapshot<'_>,
    rows: usize,
    cols: usize,
) -> (yinz_builtins::status_render::StatusFrame, Vec<StatusCells>) {
    let frame = yinz_builtins::status_render::render(state, rows, cols);
    for range in [&frame.new_pane, &frame.floating].into_iter().flatten() {
        assert!(range.start < range.end && range.end <= cols);
    }
    let cells = frame
        .rows
        .iter()
        .map(|row| {
            let (cells, wrapped) = status_row_cells(state.mode_info, row, cols);
            assert!(
                !wrapped,
                "{:?} {rows}x{cols}: {}",
                state.mode_info.mode,
                status_cell_text(&cells)
            );
            cells
        })
        .collect();
    (frame, cells)
}

fn status_snapshot<'a>(
    mode: &'a ModeInfo,
    tabs: &'a [TabInfo],
) -> yinz_builtins::status_render::StatusSnapshot<'a> {
    use yinz_builtins::status_render::{AgentCounts, StatusSnapshot};
    StatusSnapshot {
        mode_info: mode,
        tabs,
        segments: &[],
        classic: false,
        hint_revealed: false,
        tip_name: "quicknav",
        counts: AgentCounts::default(),
        time: "00:00",
        date: "Mon Dec 14",
        session_usage: None,
        usage: None,
        usage_stale: false,
        copied: None,
        clipboard_failure: false,
        new_pane_hovered: false,
        floating_hovered: false,
    }
}

#[test]
fn rust_status_cells_and_hit_regions_fit() {
    use yinz_builtins::status_render::{render, AgentCounts, StatusFrame, WeeklyUsage};
    use yinz_types::{geometry::Direction, tab_bar::TabGroupInfo};

    let switch = |input_mode| Action::SwitchToMode { input_mode };
    let new_pane = Action::NewPane {
        direction: None,
        pane_name: None,
        start_suppressed: false,
    };
    let binding = |key: &str, actions| (key.parse().unwrap(), actions);
    let mut mode = ModeInfo::default();
    mode.capabilities.arrow_fonts = true;
    let state = status_snapshot(&mode, &[]);
    for (rows, cols) in [(0, 5), (1, 0), (2, 0)] {
        assert_eq!(render(&state, rows, cols), StatusFrame::default());
    }
    for cols in 1..=20 {
        for rows in [1, 2] {
            check_status(&state, rows, cols);
        }
    }
    mode.keybinds = vec![(
        InputMode::Normal,
        vec![binding("Ctrl p", vec![switch(InputMode::Pane)])],
    )];
    let mut state = status_snapshot(&mode, &[]);
    state.hint_revealed = true;
    for cols in 4..=23 {
        let (_, cells) = check_status(&state, 1, cols);
        if cols < 8 {
            assert_eq!(status_cell_text(&cells[0]), " ".repeat(cols));
        }
    }

    for plain in [true, false] {
        let mut mode = ModeInfo::default();
        mode.capabilities.arrow_fonts = plain;
        if !plain {
            rgb_theme(&mut mode);
        }
        let tabs = [TabInfo {
            active: true,
            are_floating_panes_visible: true,
            ..Default::default()
        }];
        let arrow = if plain { "" } else { "" };
        let ribbon_width = if plain { 2 } else { 4 };
        for (key, shown_key, key_width) in [
            ("Ctrl n", "Ctrl n", 8),
            ("Ctrl 界", "Ctrl 界", 9),
            ("Alt n", "n", 0),
        ] {
            mode.keybinds = vec![(
                InputMode::Normal,
                vec![
                    binding(key, vec![new_pane.clone()]),
                    binding("Alt f", vec![Action::ToggleFloatingPanes]),
                ],
            )];
            let inline = key_width == 0;
            let mut state = status_snapshot(&mode, &tabs);
            state.hint_revealed = true;
            state.new_pane_hovered = true;
            let prefix_width = if inline { 6 } else { 0 };
            let floating_width = if inline { 4 } else { 7 } + "Floating".len() + ribbon_width;
            let short_width = prefix_width
                + (if inline { 4 } else { key_width })
                + "New".len()
                + ribbon_width
                + floating_width;
            let long_width = short_width + "New Pane".len() - "New".len();
            for cols in [
                short_width - 1,
                short_width,
                short_width + 1,
                long_width - 1,
                long_width,
                long_width + 1,
                72,
            ] {
                for hover_floating in [false, true] {
                    state.floating_hovered = hover_floating;
                    let (frame, cells) = check_status(&state, 1, cols);
                    if cols < short_width {
                        assert_eq!((frame.new_pane, frame.floating), (None, None));
                        continue;
                    }
                    let label = if cols < long_width { "New" } else { "New Pane" };
                    let (expected_pane, expected_floating) = if inline {
                        (
                            format!("{arrow} <n> {label} {arrow}"),
                            format!("{arrow} <f> Floating {arrow}"),
                        )
                    } else {
                        (
                            format!(" {shown_key} {arrow} {label} {arrow}"),
                            format!(" Alt f {arrow} Floating {arrow}"),
                        )
                    };
                    let pane = frame.new_pane.unwrap();
                    let floating = frame.floating.unwrap();
                    assert_eq!(pane.end, floating.start);
                    assert_eq!(
                        floating.end,
                        if cols == short_width || cols == long_width {
                            cols
                        } else {
                            cols - 1
                        }
                    );
                    let mut col = 0;
                    let mut text_by_range = [String::new(), String::new()];
                    for cell in &cells[0] {
                        if pane.contains(&col) {
                            text_by_range[0].push_str(&cell.text());
                        }
                        if floating.contains(&col) {
                            text_by_range[1].push_str(&cell.text());
                        }
                        col += cell.width();
                    }
                    assert_eq!(text_by_range, [expected_pane, expected_floating]);
                    let target = |col| (pane.contains(&col), floating.contains(&col));
                    assert_eq!(target(pane.start), (true, false));
                    assert_eq!(target(pane.end - 1), (true, false));
                    assert_eq!(target(pane.end), (false, true));
                    assert_eq!(target(floating.end - 1), (false, true));
                    assert_eq!(target(floating.end), (false, false));
                    if let Some(before) = pane.start.checked_sub(1) {
                        assert_eq!(target(before), (false, false));
                    }
                    if inline {
                        assert!(pane.start >= prefix_width);
                        assert!(status_cell_text(&cells[0]).contains("Alt + "));
                    }
                }
            }
        }

        let mut mode = shipped(InputMode::Normal);
        mode.capabilities.arrow_fonts = plain;
        mode.keybinds = vec![
            (
                InputMode::Normal,
                vec![
                    binding("Ctrl p", vec![switch(InputMode::Pane)]),
                    binding("Ctrl t", vec![switch(InputMode::Tab)]),
                    binding("Alt n", vec![new_pane.clone()]),
                    binding("Alt f", vec![Action::ToggleFloatingPanes]),
                    binding(
                        "Alt h",
                        vec![Action::MoveFocusOrTab {
                            direction: Direction::Left,
                        }],
                    ),
                    binding(
                        "Alt Left",
                        vec![Action::MoveFocusOrTab {
                            direction: Direction::Left,
                        }],
                    ),
                    binding(
                        "Alt +",
                        vec![Action::Resize {
                            resize: yinz_types::geometry::Resize::Increase,
                            direction: None,
                        }],
                    ),
                    binding(
                        "Alt -",
                        vec![Action::Resize {
                            resize: yinz_types::geometry::Resize::Decrease,
                            direction: None,
                        }],
                    ),
                    binding("Alt [", vec![Action::GoToPreviousTabGroup]),
                    binding("Alt ]", vec![Action::GoToNextTabGroup]),
                    binding("Alt a", vec![Action::PreviousSwapLayout]),
                    binding("Alt z", vec![Action::NextSwapLayout]),
                ],
            ),
            (
                InputMode::Pane,
                vec![
                    binding("Ctrl p", vec![switch(InputMode::Normal)]),
                    binding(
                        "Shift x",
                        vec![Action::ToggleFloatingPanes, switch(InputMode::Normal)],
                    ),
                    binding("Alt n", vec![new_pane.clone()]),
                    binding("Alt f", vec![Action::ToggleFloatingPanes]),
                ],
            ),
        ];
        let mut tabs = [
            TabInfo {
                active: true,
                selectable_tiled_panes_count: 2,
                active_swap_layout_name: Some("vertical".into()),
                ..Default::default()
            },
            TabInfo {
                group: Some(TabGroupInfo {
                    id: 1,
                    name: "work".into(),
                }),
                ..Default::default()
            },
        ];
        for cols in 1..=114 {
            let mut state = status_snapshot(&mode, &tabs);
            state.hint_revealed = true;
            check_status(&state, 1, cols);
            state.classic = true;
            check_status(&state, 1, cols);
            check_status(&state, 2, cols);
        }
        for group_case in 0..4 {
            let mut candidate = mode.clone();
            let mut tabs = tabs.clone();
            match group_case {
                1 => tabs[0].group = tabs[1].group.clone(),
                2 => candidate.tab_groups = Some(false),
                3 => candidate.keybinds[0]
                    .1
                    .retain(|(_, actions)| !matches!(actions[0], Action::MoveFocusOrTab { .. })),
                _ => (),
            }
            let mut state = status_snapshot(&candidate, &tabs);
            state.hint_revealed = true;
            let (_, cells) = check_status(&state, 1, 180);
            assert_eq!(
                status_cell_text(&cells[0]).contains("Switch group"),
                group_case == 0
            );
        }

        let session = serde_json::from_value(json!({
            "total_tokens": 12500,
            "cost": {"micros": 50, "currency": "USD", "estimated": true}
        }))
        .unwrap();
        for usage in [
            None,
            Some(WeeklyUsage::Unknown),
            Some(WeeklyUsage::Percent(73)),
        ] {
            for cols in 20..=74 {
                let mut state = status_snapshot(&mode, &tabs);
                state.counts = AgentCounts {
                    busy: 12,
                    waiting: 3,
                    idle: 4,
                };
                state.session_usage = Some(&session);
                state.usage = usage;
                state.usage_stale = matches!(usage, Some(WeeklyUsage::Percent(_)));
                check_status(&state, 1, cols);
            }
        }

        for active_mode in [InputMode::Pane, InputMode::RenamePane, InputMode::Locked] {
            mode.mode = active_mode;
            for cols in 1..=67 {
                for (classic, rows) in [(false, 1), (true, 1), (true, 2)] {
                    let mut state = status_snapshot(&mode, &tabs);
                    state.classic = classic;
                    check_status(&state, rows, cols);
                }
            }
        }
        mode.mode = InputMode::Normal;
        for (fullscreen, floating, expected) in [
            (
                false,
                true,
                "FLOATING PANES VISIBLE): Press Ctrl p, <Shift x> to hide.",
            ),
            (true, false, "FULLSCREEN): + 3 hidden panes"),
            (true, true, "FULLSCREEN): + 3 hidden panes"),
        ] {
            tabs[0].is_fullscreen_active = fullscreen;
            tabs[0].are_floating_panes_visible = floating;
            tabs[0].panes_to_hide = 3;
            let state = status_snapshot(&mode, &tabs);
            let (_, cells) = check_status(&state, 2, 100);
            assert!(status_cell_text(&cells[1]).contains(expected));
        }

        for copied in [
            None,
            Some(CopyDestination::System),
            Some(CopyDestination::Primary),
            Some(CopyDestination::Command),
        ] {
            let mut state = status_snapshot(&mode, &tabs);
            state.copied = copied;
            state.clipboard_failure = true;
            state.hint_revealed = true;
            let (_, cells) = check_status(&state, 1, 80);
            assert!(status_cell_text(&cells[0]).contains(if copied.is_some() {
                "Text "
            } else {
                " Error "
            }));
            check_status(&state, 2, 80);
        }
        for dimmed in [false, true] {
            let mut mode = mode.clone();
            mode.session_dimmed = Some(dimmed);
            mode.session_ascended = Some(!dimmed);
            mode.nested_ascend_keys = vec!["Ctrl 界".parse().unwrap()];
            mode.nested_descend_keys = vec!["Esc".parse().unwrap()];
            let mut state = status_snapshot(&mode, &tabs);
            state.copied = Some(CopyDestination::Command);
            state.clipboard_failure = true;
            for cols in [3, 4, 9, 11, 15, 18, 20, 80] {
                for (classic, rows) in [(false, 1), (true, 1), (true, 2)] {
                    state.classic = classic;
                    let (_, cells) = check_status(&state, rows, cols);
                    assert!(!status_cell_text(cells.last().unwrap()).contains("Text"));
                }
            }
        }
    }

    // Expected cells for the classic width correction and single-line label normalization.
    let mut mode = shipped(InputMode::Locked);
    mode.capabilities.arrow_fonts = true;
    mode.keybinds.clear();
    mode.style.colors.text_unselected.background = yinz_types::data::PaletteColor::EightBit(17);
    mode.style.colors.ribbon_unselected.base = yinz_types::data::PaletteColor::EightBit(33);
    mode.style.colors.ribbon_unselected.background = yinz_types::data::PaletteColor::EightBit(44);
    mode.style.colors.text_unselected.base = yinz_types::data::PaletteColor::EightBit(55);
    mode.style.colors.text_unselected.emphasis_3 = yinz_types::data::PaletteColor::EightBit(66);
    for (name, widths) in [("界界", &[5, 6, 7, 10][..]), ("A\rB", &[10][..])] {
        let tabs = [TabInfo {
            active: true,
            active_swap_layout_name: Some(name.into()),
            ..Default::default()
        }];
        let mut state = status_snapshot(&mode, &tabs);
        state.clipboard_failure = true;
        for &cols in widths {
            let frame = render(&state, 2, cols);
            let expected_strip = if cols == 5 {
                "\x1b[48;5;17m\x1b[0K".to_owned()
            } else {
                let (name, indicator_width) = if name == "界界" {
                    ("界界", 6)
                } else {
                    ("AB", 4)
                };
                let spaces = " ".repeat(cols - indicator_width);
                format!("\x1b[1;38;5;55;48;5;17m{spaces}\x1b[0m\x1b[2;3;38;5;33;48;5;44m {name} \x1b[0m\x1b[48;5;17m\x1b[0K")
            };
            let failure = " Error using the system clipboard.";
            let expected_second =
                format!("\x1b[m\x1b[1;38;5;66m{}\x1b[0m\x1b[0K", &failure[..cols]);
            for (actual, expected) in frame.rows.iter().zip([expected_strip, expected_second]) {
                let (actual, wrapped) = status_row_cells(&mode, actual, cols);
                assert!(!wrapped);
                assert_eq!(actual, status_row_cells(&mode, &expected, cols).0);
            }
        }
    }
}

#[test]
fn rust_classic_fullscreen_keeps_hidden_pane_count_whole() {
    use yinz_builtins::status_render::render;
    use yinz_types::data::PaletteColor::EightBit;

    let tabs = [TabInfo {
        active: true,
        is_fullscreen_active: true,
        panes_to_hide: 12,
        ..Default::default()
    }];
    for (input_mode, rows, locked) in [
        (InputMode::Normal, 2, ""),
        (InputMode::Locked, 1, " -- INTERFACE LOCKED -- "),
    ] {
        let mut mode = shipped(input_mode);
        mode.capabilities.arrow_fonts = true;
        mode.style.colors.text_unselected.base = EightBit(55);
        mode.style.colors.text_unselected.emphasis_0 = EightBit(66);
        mode.style.colors.text_unselected.emphasis_2 = EightBit(77);
        let mut state = status_snapshot(&mode, &tabs);
        state.classic = true;
        let count = "\x1b[1;38;5;55m): + \x1b[1;38;5;77m12";
        let full = format!("{count}\x1b[1;38;5;55m hidden panes");
        for (width, suffix) in [
            (18, "\x1b[1;38;5;55m)"),
            (12, ""),
            (13, "\x1b[1;38;5;55m)"),
            (17, "\x1b[1;38;5;55m)"),
            (19, count),
            (32, &full),
            (33, &full),
        ] {
            let cols = locked.len() + width;
            let frame = render(&state, rows, cols);
            assert_eq!(frame.rows.len(), rows);
            let (cells, wrapped) = status_row_cells(&mode, &frame.rows[rows - 1], cols);
            assert!(!wrapped, "{input_mode:?}, {cols} columns");
            let expected =
                format!("\x1b[1;38;5;55m{locked} (\x1b[1;38;5;66mFULLSCREEN{suffix}\x1b[0m\x1b[0K");
            let expected = status_row_cells(&mode, &expected, cols).0;
            assert!(
                cells == expected,
                "{input_mode:?}, {cols} columns: got {:?}, expected {:?}",
                status_cell_text(&cells),
                status_cell_text(&expected),
            );
        }
    }
}

#[test]
fn rust_classic_floating_guidance_keeps_shortcuts_whole() {
    use yinz_builtins::status_render::render;
    use yinz_types::{data::PaletteColor::EightBit, geometry::Direction};

    let mut mode = shipped(InputMode::Normal);
    mode.capabilities.arrow_fonts = true;
    mode.style.colors.text_unselected.base = EightBit(55);
    mode.style.colors.text_unselected.emphasis_0 = EightBit(66);
    mode.style.colors.text_unselected.emphasis_2 = EightBit(77);
    let tabs = [TabInfo {
        active: true,
        are_floating_panes_visible: true,
        ..Default::default()
    }];
    let switch = |input_mode| Action::SwitchToMode { input_mode };
    let status = " (FLOATING PANES VISIBLE)";
    for (pane, pane_cols, toggle, toggle_cols) in [
        ("F12", 3, "F10", 3),
        ("\u{600}", 1, "w", 1),
        ("💻", 2, "w", 1),
    ] {
        mode.keybinds = vec![
            (
                InputMode::Normal,
                vec![
                    (pane.parse().unwrap(), vec![switch(InputMode::Pane)]),
                    (
                        "F1".parse().unwrap(),
                        vec![Action::MoveFocusOrTab {
                            direction: Direction::Left,
                        }],
                    ),
                ],
            ),
            (
                InputMode::Pane,
                vec![(
                    toggle.parse().unwrap(),
                    vec![Action::ToggleFloatingPanes, switch(InputMode::Normal)],
                )],
            ),
        ];
        let state = status_snapshot(&mode, &tabs);
        let full_width = status.len() + ": Press , <> to hide.".len() + pane_cols + toggle_cols;
        let guidance = format!(
            "\x1b[1;38;5;55m): Press \x1b[1;38;5;77m{pane}\x1b[1;38;5;55m, <\
             \x1b[1;38;5;77m{toggle}\x1b[1;38;5;55m> to hide."
        );
        for cols in status.len() - 1..=full_width + 1 {
            let frame = render(&state, 2, cols);
            let (cells, wrapped) = status_row_cells(&mode, &frame.rows[1], cols);
            assert!(!wrapped, "{pane:?}, {toggle:?}, {cols} columns");
            let suffix = if cols >= full_width {
                &guidance
            } else if cols == status.len() - 1 {
                ""
            } else {
                "\x1b[1;38;5;55m)"
            };
            let expected = format!(
                "\x1b[1;38;5;55m (\x1b[1;38;5;66mFLOATING PANES VISIBLE{suffix}\x1b[0m\x1b[0K"
            );
            let expected = status_row_cells(&mode, &expected, cols).0;
            assert!(
                cells == expected,
                "{pane:?}, {toggle:?}, {cols} columns: got {:?}, expected {:?}",
                status_cell_text(&cells),
                status_cell_text(&expected),
            );
        }
    }
}

use super::reference_trace::Trace;
use serde_json::Value;
use std::{cell::Cell, rc::Rc};
use yinz_builtins::status_bar::StatusBar;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    v1, Actor, TypedReply,
};
use yinz_terminal::panes::terminal_character::TerminalCharacter;
use yinz_types::{
    data::{EventType, PluginCommand, PluginInfo, SessionInfo, SessionListSnapshot},
    internal_ids::PluginId,
    units::FractionalSeconds,
};

pub(super) const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};
pub(super) fn subscription(bar: &mut Harness<StatusBar>, id: PluginId) {
    bar.expect(
        PluginCommand::MessageToPlugin(
            agent_proto::service_api::subscribe_counts(Some(id)).unwrap(),
        ),
        TypedReply::Unit(()),
    )
    .unwrap();
}
pub(super) fn start(now: Rc<Cell<u64>>, session: SessionInfo, classic: bool) -> Harness<StatusBar> {
    use EventType::*;
    let mut bar = Harness::start(
        StatusBar::with_clock(move || (now.get() as i64, now.get())),
        parent(),
    )
    .unwrap();
    bar.expect_refused(
        PluginCommand::FsMetadata {
            path: "/tmp/status-bar-tips.cache".into(),
            follow_symlinks: false,
        },
        "empty",
    )
    .unwrap();
    bar.expect(PluginCommand::SetSelectable(false), TypedReply::Unit(()))
        .unwrap();
    zone(&mut bar, NOW, 19800);
    timer(&mut bar, 250);
    bar.expect(
        PluginCommand::Subscribe(
            [
                Timer,
                ModifiersHeld,
                ModeUpdate,
                TabUpdate,
                PaneUpdate,
                SessionUpdate,
                CopyToClipboard,
                InputReceived,
                SystemClipboardFailure,
                InitialKeybinds,
                Mouse,
            ]
            .into(),
        ),
        TypedReply::Unit(()),
    )
    .unwrap();
    bar.expect(
        PluginCommand::Subscribe([StatusSegments].into()),
        TypedReply::Unit(()),
    )
    .unwrap();
    bar.expect(
        PluginCommand::GetSessionList,
        TypedReply::SessionList(SessionListSnapshot {
            live_sessions: vec![session],
            ..Default::default()
        }),
    )
    .unwrap();
    subscription(&mut bar, PluginId::new(42));
    assert!(
        bar.load(
            CLIENT,
            [("classic".into(), classic.to_string())].into(),
            false
        )
        .unwrap()
        .loaded
    );
    bar.verify().unwrap();
    bar
}
fn zone(bar: &mut Harness<StatusBar>, now: u64, offset: i32) {
    bar.expect(
        PluginCommand::GetLocalUtcOffset {
            epoch_ms: yinz_types::units::SignedUnixMillis::new(now as i64),
            client_id: None,
            timezone: None,
        },
        TypedReply::NullableSigned(Some(offset)),
    )
    .unwrap();
}
fn timer(bar: &mut Harness<StatusBar>, ms: u64) {
    bar.expect(
        PluginCommand::SetTimeout(FractionalSeconds::new(ms as f64 / 1000.)),
        TypedReply::Unit(()),
    )
    .unwrap();
}
pub(super) fn frame(bar: &mut Harness<StatusBar>, rows: usize, cols: usize) -> String {
    let v1::Value::Frame(row) = bar.render(CLIENT, rows, cols).unwrap().value.unwrap() else {
        panic!()
    };
    row
}

struct Replay {
    trace: Trace,
    bar: Harness<StatusBar>,
    now: Rc<Cell<u64>>,
    offset: i32,
    seq: u64,
    mode: ModeInfo,
    classic: bool,
    tip: Option<String>,
    tabs: Vec<TabInfo>,
}
impl Replay {
    fn new(classic: bool) -> Self {
        let now = Rc::new(Cell::new(NOW));
        let trace = Trace::new(
            "bars",
            "status-bar",
            json!([{"classic":classic.to_string()},""]),
            std::path::Path::new("/work"),
        );
        let mut session = SessionInfo::new("work".into());
        session.is_current_session = true;
        session.plugins.insert(
            PluginId::new(42),
            PluginInfo {
                location: "yinz:agent-service".into(),
                ..Default::default()
            },
        );
        let bar = start(now.clone(), session, classic);
        let mut replay = Self {
            trace,
            bar,
            now,
            offset: 19800,
            seq: 0,
            mode: ModeInfo::default(),
            classic,
            tip: None,
            tabs: vec![],
        };
        replay.record(json!(["load"]));
        replay
    }
    fn record(&mut self, input: Value) -> Value {
        self.trace
            .replay(json!([input, self.now.get(), self.offset]), |_| panic!())
            .0
    }
    fn reload_tip(&mut self, cache: Value, configuration: &BTreeMap<String, String>) -> String {
        let result = self.record(json!(["reload_tip", cache, configuration]));
        self.tip = Some(result["wasm"].as_str().unwrap().into());
        self.tip.clone().unwrap()
    }
    fn set_offset(&mut self, offset: i32) {
        self.offset = offset;
    }
    fn at(&mut self, t: u64) {
        self.tick(t, Some(60000 - t % 60000));
    }
    fn tick(&mut self, t: u64, next: Option<u64>) {
        let previous = self.now.replace(t);
        if previous / 3600000 != t / 3600000 {
            zone(&mut self.bar, t, self.offset)
        }
        if let Some(delay) = next {
            timer(&mut self.bar, delay);
        }
        self.event(Event::Timer(FractionalSeconds::new(0.)));
    }
    fn event(&mut self, event: Event) {
        let result = self.record(json!(["update", event]));
        assert_eq!(result["wasm"], result["deno"]);
        match &event {
            Event::ModeUpdate(mode) => self.mode = mode.clone(),
            Event::TabUpdate(tabs) => self.tabs = tabs.clone(),
            Event::ModifiersHeld {
                is_live: false,
                modifiers,
            } if self.now.get() > NOW && modifiers.contains(&KeyModifier::Alt) => {
                timer(&mut self.bar, 3000)
            },
            Event::Mouse(Mouse::Hover(0, 0)) if self.now.get() > NOW => timer(&mut self.bar, 30000),
            Event::Mouse(Mouse::LeftClick(..)) => {
                for c in result["commands"].as_array().unwrap() {
                    if c == "NewPane" || c.get("ToggleFloatingPanes").is_some() {
                        self.bar
                            .expect(
                                serde_json::from_value(c.clone()).unwrap(),
                                TypedReply::Unit(()),
                            )
                            .unwrap();
                    }
                }
            },
            _ => {},
        }
        if let Event::PaneUpdate(manifest) = &event {
            let (mut busy, mut waiting, mut idle) = (0, 0, 0);
            for agent in manifest
                .panes
                .values()
                .flatten()
                .filter_map(|pane| pane.process.agent.as_ref())
            {
                use yinz_types::agent::AgentState;
                match agent.state {
                    AgentState::Exited => {},
                    AgentState::Idle => idle += 1,
                    AgentState::Waiting if agent.wait_needs_a_person => waiting += 1,
                    _ => busy += 1,
                }
            }
            self.seq += 1;
            // The recording supplied counts in PaneUpdate, before the service owned them.
            use agent_proto::service_api::{self, AgentCounts, CountsReply};
            let recipient = PluginId::new(CLIENT.id);
            let reply = CountsReply {
                counts: AgentCounts {
                    total: busy + waiting + idle,
                    busy,
                    waiting,
                    idle,
                    ..Default::default()
                },
                ..Default::default()
            };
            let send = service_api::counts(recipient, self.seq, &reply).unwrap();
            let msg = super::agent_service_parity::deliver(
                &send,
                yinz_types::data::PipeSource::Plugin(PluginId::new(42)),
                Some(recipient),
            );
            self.bar.pipe(CLIENT, msg).unwrap();
        }
        let compare_redraw = matches!(
            event,
            Event::Mouse(_)
                | Event::ModifiersHeld { .. }
                | Event::InputReceived
                | Event::CopyToClipboard(_)
                | Event::SystemClipboardFailure
        );
        let done = self.bar.update(CLIENT, event).unwrap();
        if compare_redraw {
            assert_eq!(json!(done.render_requested), result["wasm"]);
        }
        assert_eq!(done.value, Ok(v1::Value::Unit));
        self.bar
            .verify_script()
            .unwrap_or_else(|e| panic!("{} {:?} {e}", self.now.get(), result["commands"]));
    }
    pub(super) fn render(&mut self, rows: usize, cols: usize) -> String {
        self.render_cells(rows, cols)
            .iter()
            .flat_map(|row| row.iter().map(|c| c.character))
            .collect()
    }

    pub(super) fn render_cells(&mut self, rows: usize, cols: usize) -> Vec<Vec<TerminalCharacter>> {
        use yinz_terminal::panes::{grid::Grid, AnsiCode};
        let result = self.record(json!(["render", rows, cols]));
        let expected = result["wasm"].as_str().unwrap();
        let actual = result["deno"].as_str().unwrap().replace('\n', "\n\r");
        let sdk = if let Some(tip) = &self.tip {
            let mut snapshot = status_snapshot(&self.mode, &self.tabs);
            snapshot.tip_name = tip;
            yinz_builtins::status_render::render(&snapshot, rows, cols)
                .rows
                .join("\n\r")
        } else {
            frame(&mut self.bar, rows, cols)
        };
        if rows == 0 || cols == 0 {
            assert!(sdk.is_empty());
            return vec![];
        }
        let cells = |text: &str| -> Vec<Vec<TerminalCharacter>> {
            let mut grid = Grid::new(
                rows.max(1),
                cols.max(1),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                self.mode.style,
                false,
                !self.mode.capabilities.arrow_fonts,
                true,
                true,
                false,
            );
            vte::Parser::new().advance(&mut grid, text.as_bytes());
            super::runtime_parity::without_buttons(grid.as_character_lines())
        };
        let left = cells(expected);
        let right = cells(&actual);
        let sdk_cells = cells(&sdk);
        // The old bar could wrap and scroll the first row away. Require bounded rows in those cases.
        if expected
            .split('\n')
            .any(|row| status_row_cells(&self.mode, row, cols).1)
        {
            assert_eq!(left, right);
            for row in sdk.split('\n') {
                assert!(!status_row_cells(&self.mode, row, cols).1);
            }
            return sdk_cells;
        }
        // The original Agent mode predates OpenAgents.
        if self.mode.mode == InputMode::Agent {
            assert_eq!(left, right);
            return sdk_cells;
        }
        let mut sdk_expected = left.clone();
        if rows == 1 && !self.classic {
            // Preserve historical layout/style coverage while replacing the retired animation.
            for row in &mut sdk_expected {
                for i in 0..row.len() {
                    let glyph = row[i].character;
                    if "⣾⣽⣻⢿⡿⣟⣯⣷".contains(glyph) {
                        row[i].character = '●';
                    } else if "|/-\\".contains(glyph)
                        && i > 0
                        && row[i - 1].character.is_ascii_digit()
                    {
                        row[i].character = 'b';
                    }
                    let range = if glyph == '◆' {
                        let end = i
                            + 1
                            + row[i + 1..]
                                .iter()
                                .take_while(|c| c.character.is_ascii_digit())
                                .count();
                        i..end
                    } else if glyph == 'w' && i > 0 && row[i - 1].character.is_ascii_digit() {
                        let digits = row[..i]
                            .iter()
                            .rev()
                            .take_while(|c| c.character.is_ascii_digit())
                            .count();
                        i - digits..i + 1
                    } else {
                        continue;
                    };
                    for cell in &mut row[range] {
                        cell.styles.update(|style| {
                            style.foreground =
                                Some(self.mode.style.colors.exit_code_error.base.into());
                            style.bold = Some(AnsiCode::On);
                            style.dim = Some(AnsiCode::Reset);
                        });
                    }
                }
            }
        }
        for (runtime, left, right) in [("Deno", &left, &right), ("SDK", &sdk_expected, &sdk_cells)]
        {
            if left != right {
                let plain = |rows: &[Vec<TerminalCharacter>]| {
                    rows.iter()
                        .map(|row| row.iter().map(|c| c.character).collect::<String>())
                        .collect::<Vec<_>>()
                };
                let first = left
                    .iter()
                    .zip(right)
                    .enumerate()
                    .find_map(|(row, (a, b))| {
                        a.iter().zip(b).enumerate().find(|(_, (a, b))| a != b).map(
                            |(col, (a, b))| {
                                (row, col, a.character, &a.styles, b.character, &b.styles)
                            },
                        )
                    });
                panic!("{:?} {rows}x{cols}:\nWasm: {:?}\n{runtime}: {:?}\nfirst different cell (position, characters and styles): {first:?}", self.mode.mode, plain(left), plain(right));
            }
        }
        sdk_cells
    }
}
#[test]
fn group_navigation_hint_follows_pane_navigation_and_distinct_group_ids() {
    use yinz_types::{
        data::InputMode, input::actions::Action, keys::KeyWithModifier, tab_bar::TabGroupInfo,
    };

    let config = yinz_config::config::Config::from_kdl(
        include_str!("../../../../yinz-config/assets/config/default.kdl"),
        None,
    )
    .unwrap();
    let mut mode = ModeInfo {
        keybinds: config.keybinds.to_keybinds_vec(),
        ..Default::default()
    };
    let mut tabs = vec![
        TabInfo {
            active: true,
            selectable_tiled_panes_count: 1,
            ..Default::default()
        },
        TabInfo::default(),
    ];
    let draw = |bar: &mut Harness<StatusBar>| {
        status_cell_text(&status_row_cells(&ModeInfo::default(), &frame(bar, 1, 300), 300).0)
    };
    let mut status = start(
        Rc::new(Cell::new(NOW)),
        SessionInfo {
            is_current_session: true,
            plugins: [(
                PluginId::new(42),
                PluginInfo {
                    location: "yinz:agent-service".into(),
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        },
        false,
    );
    status
        .update(CLIENT, Event::ModeUpdate(mode.clone()))
        .unwrap();
    status
        .update(
            CLIENT,
            Event::ModifiersHeld {
                modifiers: [KeyModifier::Alt].into(),
                is_live: true,
            },
        )
        .unwrap();
    for (ids, visible) in [([0, 0], false), ([0, 2], true), ([2, 2], false)] {
        for (tab, id) in tabs.iter_mut().zip(ids) {
            tab.group = Some(TabGroupInfo {
                id,
                name: "same".into(),
            });
        }
        status
            .update(CLIENT, Event::TabUpdate(tabs.clone()))
            .unwrap();
        let frame = draw(&mut status);
        assert_eq!(frame.contains("Switch group"), visible, "{frame}");
        if visible {
            assert!(frame.contains("Shift h|Shift l"), "{frame}");
        }
    }
    tabs[1].group.as_mut().unwrap().id = 3;
    status
        .update(CLIENT, Event::TabUpdate(tabs.clone()))
        .unwrap();
    for input_mode in [InputMode::Locked, InputMode::Select, InputMode::Tab] {
        mode.mode = input_mode;
        status
            .update(CLIENT, Event::ModeUpdate(mode.clone()))
            .unwrap();
        let frame = draw(&mut status);
        assert!(
            !frame.contains("Switch group") && !frame.contains("Groups"),
            "{frame}"
        );
    }

    mode.mode = InputMode::Normal;
    let normal = &mut mode
        .keybinds
        .iter_mut()
        .find(|(mode, _)| *mode == InputMode::Normal)
        .unwrap()
        .1;
    for (shortcut, action) in [
        ("Ctrl Shift j", Action::GoToPreviousTabGroup),
        ("Ctrl Shift k", Action::GoToNextTabGroup),
    ] {
        normal.retain(|(_, actions)| !actions.contains(&action));
        normal.push((shortcut.parse::<KeyWithModifier>().unwrap(), vec![action]));
    }
    status
        .update(CLIENT, Event::ModeUpdate(mode.clone()))
        .unwrap();
    let frame = draw(&mut status);
    assert!(
        frame.contains("Switch group") && frame.contains("Ctrl-Shift <j|k>"),
        "{frame}"
    );
    let normal = &mut mode
        .keybinds
        .iter_mut()
        .find(|(mode, _)| *mode == InputMode::Normal)
        .unwrap()
        .1;
    normal.retain(|(_, actions)| {
        !actions.iter().any(|action| {
            matches!(
                action,
                Action::MoveFocusOrTab { .. } | Action::MoveFocus { .. }
            )
        })
    });
    status
        .update(CLIENT, Event::ModeUpdate(mode.clone()))
        .unwrap();
    assert!(!draw(&mut status).contains("Switch group"));
}

#[test]
fn status_segments_fit_in_grid_cells_without_moving_existing_buttons() {
    use yinz_types::data::{StatusSegmentView, StatusStyle};
    let tabs = [TabInfo {
        active: true,
        active_swap_layout_name: Some("vertical".into()),
        ..Default::default()
    }];
    let segments = ["建造", "job", "x"].map(|text| StatusSegmentView {
        text: text.into(),
        style: StatusStyle::Warning,
        handle: Some(text.into()),
    });
    for (classic, rows) in [(false, 1), (true, 1), (true, 2)] {
        for mode in [InputMode::Normal, InputMode::Pane] {
            let mode = shipped(mode);
            let mut state = status_snapshot(&mode, &tabs);
            state.classic = classic;
            state.hint_revealed = true;
            let mut saw_highest_alone = false;
            for cols in 1..=210 {
                state.segments = &[];
                let (base, original) = check_status(&state, rows, cols);
                state.segments = &segments;
                let (frame, cells) = check_status(&state, rows, cols);
                assert_eq!(base.new_pane, frame.new_pane);
                assert_eq!(base.floating, frame.floating);
                if frame.segment_actions.is_empty() {
                    assert_eq!(frame.rows, base.rows);
                }
                if rows > 1 {
                    assert_eq!(cells[1], original[1]);
                }
                let mut previous = None;
                for (range, index) in &frame.segment_actions {
                    assert!(previous.is_none_or(|i| i < *index));
                    previous = Some(*index);
                    let mut col = 0;
                    let mut text = String::new();
                    for cell in &cells[0] {
                        if range.contains(&col) {
                            text.push_str(&cell.text());
                        }
                        col += cell.width();
                    }
                    assert_eq!(text, segments[*index].text, "cols={cols}, range={range:?}");
                }
                saw_highest_alone |= matches!(frame.segment_actions.as_slice(), [(_, 0)]);
            }
            assert!(
                saw_highest_alone,
                "mode={:?} classic={classic} rows={rows}",
                mode.mode
            );
        }
    }
}
