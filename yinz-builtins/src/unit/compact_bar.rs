use super::{render_bar, tooltip::shortcut_rows, visible_tabs, Region, Target, TooltipLayout};
use yinz_plugin_sdk::types::{
    data::{ClientId, InputMode, ModeInfo, TabInfo},
    geometry::Direction,
    input::actions::Action,
    internal_ids::{SessionName, TabPosition},
    keys::{BareKey, KeyModifier, KeyWithModifier},
    multiplayer::ColorSlot,
    text::sanitize,
};

#[path = "compact_bar/over_ssh.rs"]
mod over_ssh;

fn simplified() -> ModeInfo {
    let mut mode = ModeInfo::default();
    mode.update_arrow_fonts(false);
    mode
}

fn tabs(names: &[&str], active: usize) -> Vec<TabInfo> {
    names
        .iter()
        .enumerate()
        .map(|(i, name)| TabInfo {
            position: TabPosition::new(i * 3 + 2),
            name: (*name).into(),
            active: active == i,
            ..Default::default()
        })
        .collect()
}

fn region(columns: std::ops::Range<usize>, position: usize) -> Region {
    Region {
        columns,
        target: Target::Tab(TabPosition::new(position)),
    }
}

fn host_name(columns: std::ops::Range<usize>) -> Region {
    Region {
        columns,
        target: Target::HostName,
    }
}

#[test]
fn compact_tab_regions_follow_order_and_nearest_hidden_positions() {
    let mode = simplified();
    let names = ["abcdefgh"; 5];
    for (active, cols, expected) in [
        (
            0,
            23,
            vec![host_name(0..6), region(14..17, 2), region(17..23, 5)],
        ),
        (
            2,
            29,
            vec![
                host_name(0..6),
                region(14..20, 5),
                region(20..23, 8),
                region(23..29, 11),
            ],
        ),
        (
            4,
            23,
            vec![host_name(0..6), region(14..20, 11), region(20..23, 14)],
        ),
    ] {
        let mut tabs = tabs(&names, active);
        tabs[active].name = "a".into();
        assert_eq!(
            render_bar(&mode, &tabs, "", None, false, cols).regions,
            expected
        );
    }
    assert_eq!(visible_tabs(&[5; 5], 2, 22, 0), (0..3, true));
    assert_eq!(visible_tabs(&[10; 11], 0, 26, 0), (0..2, true));
    assert_eq!(super::marker_label(9_999, false), " +9999 → ");
    assert_eq!(super::marker_label(10_000, true), " ← +many ");
}

#[test]
fn compact_tab_marker_gives_way_to_a_fitting_final_tab() {
    let mode = simplified();
    let tabs = tabs(&["a", "b"], 0);
    for cols in 20..=22 {
        let frame = render_bar(&mode, &tabs, "", None, false, cols);
        assert_eq!(
            frame.regions,
            [host_name(0..6), region(14..17, 2), region(17..20, 5)]
        );
        assert_eq!(
            sanitize(&frame.output),
            format!(" Yinz  NORMAL  a  b {}", " ".repeat(cols - 20))
        );
    }
    assert_eq!(
        render_bar(&mode, &tabs, "", None, false, 19).regions,
        [host_name(0..6), region(6..9, 2), region(9..12, 5)]
    );
    assert!(render_bar(&mode, &tabs, "", None, false, 0)
        .output
        .is_empty());
    assert!(render_bar(&mode, &[], "", None, false, 100)
        .output
        .is_empty());
    let narrow = render_bar(&mode, &tabs, "hostname", None, false, 1);
    assert_eq!(sanitize(&narrow.output), "…");
    assert_eq!(narrow.regions, [host_name(0..1)]);
}

#[test]
fn compact_tab_titles_fit_with_scalar_widths_and_grapheme_boundaries() {
    let mut mode = simplified();
    let tabs = tabs(&["界e\u{301}👩\u{200d}💻xyz"], 0);
    let frame = render_bar(&mode, &tabs, "", None, false, 24);
    assert_eq!(frame.regions, [host_name(0..6), region(14..24, 2)]);
    assert!(sanitize(&frame.output).ends_with(" 界e\u{301}👩\u{200d}💻… "));
    let frame = render_bar(&mode, &tabs, "", None, false, 22);
    assert!(sanitize(&frame.output).ends_with(" 界e\u{301}…   "));

    mode.update_arrow_fonts(true);
    let frame = render_bar(&mode, &tabs, "", None, false, 32);
    assert_eq!(frame.regions, [host_name(0..6), region(14..28, 2)]);
    assert!(sanitize(&frame.output).contains(" 界e\u{301}👩\u{200d}💻xyz "));
}

#[test]
fn compact_flags_slots_and_swap_use_the_rendered_cells() {
    let mut mode = simplified();
    let mut tabs = tabs(&["log"], 0);
    let active = &mut tabs[0];
    active.is_fullscreen_active = true;
    active.is_sync_panes_active = true;
    active.is_flashing_bell = true;
    active.other_focused_clients = vec![ClientId::new(1), ClientId::new(48)];
    active.other_focused_client_slots = vec![None, ColorSlot::new(3)];
    active.active_swap_layout_name = Some("wide界".into());
    let selected = render_bar(&mode, &tabs, "", None, false, 80);
    assert_eq!(selected.regions, [host_name(0..6), region(14..39, 2)]);
    let line = sanitize(&selected.output);
    assert!(line.contains(" log (FULLSCREEN) [!] [ ]"));
    assert!(line.ends_with(" WIDE界 "));
    tabs[0].is_swap_layout_dirty = true;
    let dirty = render_bar(&mode, &tabs, "", None, false, 80);
    assert_eq!(dirty.regions, selected.regions);
    assert_eq!(sanitize(&dirty.output), line);
    assert_ne!(dirty.output, selected.output);
    tabs[0].other_focused_client_slots.clear();
    let legacy = render_bar(&mode, &tabs, "", None, false, 80);
    assert_eq!(legacy.regions, dirty.regions);
    assert_ne!(legacy.output, dirty.output);
    tabs[0].other_focused_client_slots = vec![None, None];
    assert_eq!(
        render_bar(&mode, &tabs, "", None, false, 80).regions,
        [host_name(0..6), region(14..38, 2)]
    );

    tabs[0].is_swap_layout_dirty = false;
    tabs[0].name.clear();
    mode.mode = InputMode::Locked;
    let locked = render_bar(&mode, &tabs, "", None, false, 80);
    assert!(locked.output.contains("\x1b[3;"));
    assert!(sanitize(&locked.output).ends_with(" WIDE界 "));
    mode.mode = InputMode::RenameTab;
    let rename = sanitize(&render_bar(&mode, &tabs, "", None, false, 80).output);
    assert!(rename.contains(" Enter name... (FULLSCREEN) [!] "));
    assert!(rename.ends_with(' '));
    assert!(!rename.contains("WIDE"));
}

#[test]
fn compact_breadcrumb_and_nested_hints_bound_input_and_output() {
    let mut mode = simplified();
    mode.session_name = Some(SessionName::new("\u{301}child"));
    mode.session_ancestry = vec![SessionName::new("host")];
    mode.host_fullscreen = Some(true);
    mode.session_ascended = Some(true);
    mode.nested_descend_keys = vec!["Ctrl d".parse().unwrap()];
    let tabs = tabs(&["a"], 0);
    let frame = render_bar(&mode, &tabs, "", None, false, 80);
    assert_eq!(
        frame.regions,
        [
            host_name(0..6),
            Region {
                columns: 6..14,
                target: Target::HostSession
            },
            region(30..33, 2),
        ]
    );
    let line = sanitize(&frame.output);
    assert!(line.starts_with(" Yinz (host ▸ ◌\u{301}child) "));
    assert!(line.ends_with(" Descend: <Ctrl d>"));
    let line = sanitize(&render_bar(&mode, &tabs, "", None, false, 46).output);
    assert!(line.ends_with(" host session"));
    mode.session_dimmed = Some(true);
    assert!(
        sanitize(&render_bar(&mode, &tabs, "", None, false, 80).output)
            .ends_with(" Ascend: <unbound>")
    );
    mode.style.hide_session_name = true;
    assert_eq!(
        render_bar(&mode, &tabs, "", None, false, 80).regions,
        [host_name(0..6), region(14..17, 2)]
    );
}

fn bindings(mode: InputMode, keys: &[(char, Vec<Action>)]) -> ModeInfo {
    ModeInfo {
        mode,
        keybinds: vec![(
            mode,
            keys.iter()
                .map(|(key, actions)| (KeyWithModifier::new(BareKey::Char(*key)), actions.clone()))
                .collect(),
        )],
        ..simplified()
    }
}

fn rows(mode: &ModeInfo) -> Vec<String> {
    shortcut_rows(mode)
        .into_iter()
        .map(|(keys, description)| format!("{} {description}", keys.display()))
        .collect()
}

#[test]
fn compact_shortcuts_group_directions_and_keep_binding_order() {
    let focus = Action::MoveFocus {
        direction: Direction::Right,
    };
    let mut mode = bindings(
        InputMode::Pane,
        &[
            ('z', vec![focus.clone()]),
            ('l', vec![focus.clone()]),
            ('→', vec![focus.clone()]),
            ('h', vec![focus.clone()]),
            ('a', vec![focus.clone()]),
            ('→', vec![focus.clone()]),
            ('←', vec![focus.clone()]),
            ('q', vec![Action::CloseFocus]),
        ],
    );
    assert_eq!(
        rows(&mode),
        ["<hl>/<←→>/<z>/<a> Move focus", "<q> Close pane"]
    );
    mode.keybinds[0].1[0]
        .0
        .key_modifiers
        .insert(KeyModifier::Ctrl);
    assert_eq!(rows(&mode)[0], "<hl>/<←→>/<Ctrl z>/<a> Move focus");

    let mode = bindings(
        InputMode::Resize,
        &[
            (
                '=',
                vec![Action::Resize {
                    resize: Default::default(),
                    direction: None,
                }],
            ),
            (
                '+',
                vec![Action::Resize {
                    resize: Default::default(),
                    direction: None,
                }],
            ),
            (
                '-',
                vec![Action::Resize {
                    resize: yinz_plugin_sdk::types::geometry::Resize::Decrease,
                    direction: None,
                }],
            ),
        ],
    );
    assert_eq!(rows(&mode), ["<+-> Increase or decrease size"]);

    let mut mode = bindings(
        InputMode::Scroll,
        &[
            ('j', vec![Action::PageScrollDown]),
            ('k', vec![Action::PageScrollUp]),
        ],
    );
    mode.keybinds[0].1[0].0.bare_key = BareKey::PageDown;
    mode.keybinds[0].1[1].0.bare_key = BareKey::PageUp;
    assert_eq!(rows(&mode), ["<PgUp|PgDn> Scroll page"]);

    let mut mode = bindings(
        InputMode::Tab,
        &[
            ('g', vec![Action::MovePaneToNextTabGroup]),
            ('x', vec![Action::CloseTab, Action::GoToNextTabGroup]),
        ],
    );
    assert_eq!(
        rows(&mode),
        ["<x> Close tab", "<g> Move pane to adjacent group"]
    );
    mode.tab_groups = Some(false);
    assert!(rows(&mode).is_empty());
}

#[test]
fn compact_shortcuts_admit_default_panes_and_tabs_before_collecting_custom_bindings() {
    let pane = |pane_name| Action::NewPane {
        direction: None,
        pane_name,
        start_suppressed: true,
    };
    let tab = |tab_name| Action::NewTab {
        layout_source: None,
        unresolved_layout_dir: None,
        tiled_layout: None,
        floating_layouts: vec![],
        swap_tiled_layouts: None,
        swap_floating_layouts: None,
        tab_name,
        should_change_focus_to_new_tab: true,
        cwd: None,
        initial_panes: None,
        first_pane_unblock_condition: None,
    };
    for (input_mode, custom, default, expected) in [
        (
            InputMode::Pane,
            pane(Some("custom".into())),
            pane(None),
            "<c>/<n> New pane",
        ),
        (
            InputMode::Tab,
            tab(Some("custom".into())),
            tab(None),
            "<c>/<n> New tab",
        ),
    ] {
        assert!(rows(&bindings(input_mode, &[('c', vec![custom.clone()])])).is_empty());
        assert_eq!(
            rows(&bindings(
                input_mode,
                &[('c', vec![custom]), ('n', vec![default])]
            )),
            [expected]
        );
    }
}

#[test]
fn compact_shortcuts_normalize_exact_base_switch_sequences() {
    let base = InputMode::Locked;
    let switch = |input_mode| Action::SwitchToMode { input_mode };
    for (input_mode, action, label) in [
        (
            InputMode::Session,
            Action::ToggleCommandPalette,
            "Command palette",
        ),
        (InputMode::Agent, Action::OpenAgents, "Agents"),
        (InputMode::Session, Action::OpenSessions, "Switch session"),
    ] {
        let mut mode = bindings(
            input_mode,
            &[
                ('x', vec![switch(InputMode::Normal), action.clone()]),
                ('o', vec![switch(base), action.clone()]),
                ('t', vec![switch(base), action.clone(), Action::Quit]),
            ],
        );
        mode.base_mode = Some(base);
        assert_eq!(rows(&mode), [format!("<o> {label}")]);
    }

    let mut mode = bindings(
        InputMode::Normal,
        &[
            ('e', vec![switch(InputMode::Locked)]),
            ('a', vec![switch(InputMode::Locked)]),
        ],
    );
    mode.keybinds[0].1[0].0.bare_key = BareKey::Esc;
    assert_eq!(rows(&mode), ["a Lock"]);
    mode.keybinds[0].1[1].0.bare_key = BareKey::Enter;
    assert_eq!(rows(&mode), ["ESC/ENTER Lock"]);
}

#[test]
fn compact_shortcuts_list_the_pan_keys_only_where_they_are_bound() {
    let pan = |direction| vec![Action::PanPane { direction }];
    for input_mode in [InputMode::Scroll, InputMode::Search] {
        let scroll = ('j', vec![Action::ScrollDown]);
        let bound = bindings(
            input_mode,
            &[
                scroll.clone(),
                (',', pan(Direction::Left)),
                ('.', pan(Direction::Right)),
                (';', pan(Direction::Up)),
                ('\'', pan(Direction::Down)),
                ('v', vec![Action::FollowPaneCursor]),
            ],
        );
        let unbound = rows(&bindings(input_mode, &[scroll]));
        let mut expected = unbound.clone();
        expected.extend([
            "<,>/<.>/<;>/<'> Pan pane".into(),
            "<v> Follow cursor".into(),
        ]);
        assert_eq!(rows(&bound), expected);
        assert!(!unbound.is_empty());
    }
}

#[test]
fn compact_tooltip_sizes_literals_and_tiny_viewports() {
    let action = vec![Action::SwitchToMode {
        input_mode: InputMode::Pane,
    }];
    let mut mode = bindings(
        InputMode::Normal,
        &[('\u{8}', action.clone()), ('\u{301}', action)],
    );
    let key = &mut mode.keybinds[0].1[0].0;
    key.key_modifiers.insert(KeyModifier::Alt);
    assert_eq!(rows(&mode), [r"Alt \u{8}/\u{301} Pane"]);
    let layout = TooltipLayout::new(&mode);
    assert_eq!(layout.preferred_size(), (1, 24));
    let label = yinz_plugin_sdk::ui::Text::new(r"Alt \u{8}/\u{301} ")
        .opaque()
        .color_all(3);
    assert!(layout
        .render(1, 24)
        .contains(&yinz_plugin_sdk::ui::serialize_text(&label)));
    for (cols, dots) in [(1, "."), (2, ".."), (3, "...")] {
        assert!(layout.render(1, cols).ends_with(
            &yinz_plugin_sdk::ui::serialize_text_with_coordinates(
                &yinz_plugin_sdk::ui::Text::new(dots).opaque(),
                0,
                0,
                None,
                None,
            )
        ));
    }
    assert!(layout.render(0, 23).is_empty());
    assert!(layout.render(1, 0).is_empty());
    assert!(TooltipLayout::new(&simplified()).render(10, 10).is_empty());

    mode.mode = InputMode::RenamePane;
    let fallback = TooltipLayout::new(&mode);
    assert_eq!(fallback.preferred_size(), (3, 16));
    let table =
        yinz_plugin_sdk::ui::Table::new()
            .add_styled_row(vec![
                yinz_plugin_sdk::ui::Text::new("Renaming pane...").color_all(0)
            ]);
    assert_eq!(
        fallback.render(1, 16),
        yinz_plugin_sdk::ui::serialize_table_with_coordinates(&table, 0, 0, None, Some(1),)
    );
}

#[test]
fn compact_shared_key_labels_and_group_filter() {
    use crate::bar_hints::{mode_bindings, own_key};
    use yinz_plugin_sdk::types::internal_ids::TabNumber;
    let key = KeyWithModifier::new;
    assert_eq!(
        key(BareKey::Char('A')),
        key(BareKey::Char('a')).with_shift_modifier()
    );
    let left = key(BareKey::Left);
    assert_eq!(
        super::key_label(&left.clone().with_ctrl_modifier().with_shift_modifier()),
        "Ctrl Shift ←"
    );
    assert_eq!(
        own_key(vec![
            key(BareKey::Char('a')).with_alt_modifier(),
            key(BareKey::Right),
            left.clone()
        ]),
        [left]
    );
    let mut mode = bindings(
        InputMode::Tab,
        &[
            ('g', vec![Action::NewTabGroup]),
            ('m', vec![Action::MovePaneToNextTabGroup]),
            (
                '2',
                vec![Action::GoToTabInGroup {
                    index: TabNumber::new(2),
                }],
            ),
        ],
    );
    assert_eq!(mode_bindings(&mode, mode.mode).len(), 3);
    mode.tab_groups = Some(false);
    assert_eq!(mode_bindings(&mode, mode.mode), [&mode.keybinds[0].1[2]]);
}

#[test]
fn compact_plugin_and_pipe_bindings() {
    use yinz_plugin_sdk::types::input::layout::{PluginAlias, RunPluginOrAlias};
    let launch = Action::LaunchPlugin {
        plugin: RunPluginOrAlias::Alias(PluginAlias::new("configuration", &None, None)),
        should_float: false,
        should_open_in_place: false,
        close_replaced_pane: false,
        skip_cache: false,
        cwd: None,
        no_focus: false,
        tab_id: None,
    };
    let pipe:Action=serde_json::from_value(serde_json::json!({"KeybindPipe":{"name":"fixture_message","launch_new":false,"skip_cache":false}})).unwrap();
    let mode = bindings(
        InputMode::Session,
        &[('a', vec![launch]), ('b', vec![pipe.clone()])],
    );
    assert_eq!(rows(&mode), ["<a> Configuration"]);
    let keys =
        crate::bar_hints::action_keys(&crate::bar_hints::mode_bindings(&mode, mode.mode), &[pipe]);
    assert_eq!(keys, [KeyWithModifier::new(BareKey::Char('b'))]);
}
