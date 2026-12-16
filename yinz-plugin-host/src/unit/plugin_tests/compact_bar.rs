use super::bar_parity::{rgb_theme, shipped, Pair};
use serde_json::{json, Value};
use strum::IntoEnumIterator;
use yinz_runtime::builtins::compact_bar::{render_bar, Region, Target, TooltipLayout};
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

fn pair(configuration: &[(&str, &str)], hostname: &str) -> Pair {
    Pair::builtin(
        "compact-bar",
        configuration
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect(),
        hostname,
    )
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

fn widths(pair: &mut Pair) {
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
    let mut pair = pair(&[], "");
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
    let mut pair = pair(&[("tooltip", "Ctrl t")], "host-日本");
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
    let mut pair = pair(&[], "host");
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
        let mut pair = pair(&[("tooltip", tooltip)], "");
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
        let mut pair = pair(&configuration, "host");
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
    let mut pair = pair(&[("is_tooltip", "true")], "host");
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
    let mut pair = pair(&[("is_tooltip", "true")], "");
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
    let mut pair = pair(&[("is_tooltip", "true")], "");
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
    let mut startup = pair(&[("is_tooltip", "true")], "");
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

    let mut main = pair(&[("tooltip", "Ctrl t")], "");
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
        let mut tooltip = pair(&[("is_tooltip", "true"), ("tooltip", "Ctrl t")], "");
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

fn compact_reference() -> yinz_steel::Runtime {
    let mut runtime = yinz_steel::Runtime::new(|_, _, command| {
        panic!("compact rendering unexpectedly called the host with {command:?}")
    })
    .unwrap();
    let mut root = yinz_steel::modules::SourceRoot::file(
        &yinz_steel_builtins::asset_dir().join("compact-bar.scm"),
        None,
    )
    .unwrap();
    runtime
        .eval_with_source_root(
            r#"(require "./bar/compact-render.scm")
           (require "./bar/compact-tooltip.scm")"#,
            &mut root,
        )
        .unwrap();
    runtime
}

fn compact_eval(runtime: &mut yinz_steel::Runtime, input: Value, expression: &str) -> Value {
    runtime
        .eval(&format!(
            "(define compact-input (yinz-json-parse {})) (define compact-result {expression})",
            json!(input.to_string()),
        ))
        .unwrap();
    runtime.value("compact-result").unwrap()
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

#[test]
fn rust_compact_bar_matches_steel_cells_and_targets() {
    let mut reference = compact_reference();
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
            let state = json!({
                "hostname": "node", "modeInfo": mode, "tabs": tabs, "toggleKey": false, "tooltipActive": false,
            });
            let result = compact_eval(
                &mut reference,
                state,
                &format!("(compact-render compact-input {cols})"),
            );
            let rust = render_bar(&mode, &tabs, "node", None, false, cols);
            let (mut rendered, mut expected, mut x) = (String::new(), Vec::new(), 0);
            for part in result["parts"].as_array().unwrap() {
                rendered.push_str(part["part"].as_str().unwrap());
                let end = x + part["len"].as_u64().unwrap() as usize;
                if let Some(index) = part["tab"].as_u64() {
                    expected.push(Region {
                        columns: x..end,
                        target: Target::Tab(TabPosition::new(index as usize)),
                    });
                }
                x = end;
            }
            assert_eq!(x, cols);
            let breadcrumb = result["breadcrumb"].as_array().unwrap();
            let x = breadcrumb[0].as_u64().unwrap() as usize;
            let end = breadcrumb[1].as_u64().unwrap() as usize;
            expected.insert(
                0,
                Region {
                    columns: x..end,
                    target: Target::HostSession,
                },
            );
            assert_eq!(rust.regions, expected, "targets at {cols} columns");
            let steel = compact_cells(&mode, arrows, 1, cols, &rendered);
            let cells = compact_cells(&mode, arrows, 1, cols, &rust.output);
            assert_eq!(cells, steel, "styled bar at {cols} columns");
            if cols < 160 {
                assert!(compact_line(&cells[0]).contains("← +1"));
                assert!(compact_line(&cells[0]).contains("+2 →"));
            }
        }
    }
}

#[test]
fn rust_compact_tooltip_matches_shipped_steel_shortcuts() {
    let mut reference = compact_reference();
    for input_mode in [
        InputMode::Normal,
        InputMode::Pane,
        InputMode::Tab,
        InputMode::Resize,
        InputMode::Scroll,
        InputMode::Search,
        InputMode::Session,
    ] {
        let mut mode = compact_shipped(input_mode);
        mode.update_arrow_fonts(true);
        let rust = TooltipLayout::new(&mode);
        let (height, width) = rust.preferred_size();
        let preferred = compact_eval(
            &mut reference,
            json!(mode),
            "(compact-dimensions compact-input)",
        );
        assert_eq!(preferred, json!([height, width]), "{input_mode:?}");
        let (rows, cols) = (height + 4, width + 6);
        let steel = compact_eval(
            &mut reference,
            json!(mode),
            &format!("(compact-tooltip compact-input {rows} {cols})"),
        );
        assert_eq!(
            compact_cells(&mode, true, rows, cols, &rust.render(rows, cols)),
            compact_cells(&mode, true, rows, cols, steel.as_str().unwrap()),
            "{input_mode:?} styled tooltip",
        );
    }
}

#[test]
fn rust_compact_agent_launch_label_keeps_steel_payload_grouping() {
    let mut reference = compact_reference();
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
    let actions = compact_eval(
        &mut reference,
        json!(mode),
        "(compact-actions compact-input)",
    );
    assert_eq!(
        actions,
        json!([["<a>/<b>", "Other action"], ["<o>", "Agents"]])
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
            [Region {
                columns: 14..tab_end,
                target: Target::Tab(TabPosition::new(0))
            }]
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
    assert_eq!(frame.regions[1].columns, 17..20);

    mode.host_fullscreen = Some(true);
    mode.session_ancestry = vec!["host".into()];
    mode.session_name = Some("\u{301}child".into());
    let tabs = tabs(&["界", "b"], 0);
    let frame = render_bar(&mode, &tabs, "", None, false, 38);
    let cells = compact_cells(&mode, true, 1, 38, &frame.output);
    assert_eq!(
        frame.regions[0],
        Region {
            columns: 6..14,
            target: Target::HostSession
        }
    );
    assert_eq!(compact_cell(&cells[0], 13).text(), " ");
    assert_eq!(compact_cell(&cells[0], 14).text(), "◌\u{301}");
    assert_eq!(frame.regions[1].columns, 30..34);
    assert_eq!(compact_cell(&cells[0], 31).text(), "界");
    assert_eq!(compact_cell(&cells[0], 31).width(), 2);
    assert_eq!(frame.regions[2].columns, 34..37);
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
            assert_eq!(frame.regions.len(), tabs.len());
            for (index, region) in frame.regions.iter().enumerate() {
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
        assert_eq!(frame.regions.len(), tabs.len());
        for (index, region) in frame.regions.iter().enumerate() {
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
            assert_eq!(
                frame.regions[0],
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
            let neighbor = &frame.regions[1];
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
        let region = &frame.regions[0];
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
    assert_eq!(frame.regions[0].columns, 18..23);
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
        assert_eq!(frame.regions.len(), 2);
        for (index, region) in frame.regions.iter().enumerate() {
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
            let [active, next] = frame.regions.as_slice() else {
                panic!("{host} at {cols} columns: {:?}", frame.regions);
            };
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
            let offset = if child.is_empty() {
                assert_eq!(frame.regions.len(), 2);
                0
            } else {
                assert_eq!(line, format!("(root ▸ {child})  a {next_text}"));
                assert_eq!(
                    frame.regions[0],
                    Region {
                        columns: 0..8,
                        target: Target::HostSession,
                    }
                );
                1
            };
            assert_eq!(frame.regions[offset].target, Target::Tab(tabs[0].position));
            assert_eq!(
                frame.regions[offset + 1].target,
                Target::Tab(tabs[1].position)
            );
        }
        for cols in 24..=27 {
            let frame = render_bar(&mode, &tabs, "node", None, false, cols);
            let cells = compact_cells(&mode, true, 1, cols, &frame.output);
            let host_width = cols - 15 - tab_cols;
            let [host, active, next] = frame.regions.as_slice() else {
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
