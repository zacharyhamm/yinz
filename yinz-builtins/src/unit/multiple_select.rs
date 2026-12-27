use super::*;
use std::{cell::Cell, rc::Rc};
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    types::{
        data::PaneInfo,
        internal_ids::TerminalId,
        position::{ColumnCount, RowCount},
    },
    v1::Value,
    Actor, TypedReply,
};

const OWN: PaneId = PaneId::Plugin(PluginId::new(1));

struct Overlay {
    test: Harness<MultipleSelect>,
    now: Rc<Cell<Duration>>,
}

/// A marked terminal pane: its id and its index in each client's group.
type Marked<'a> = (u32, &'a [(u32, usize)]);

fn terminal(id: u32) -> PaneId {
    PaneId::Terminal(TerminalId::new(id))
}

fn terminals(ids: &[u32]) -> Vec<PaneId> {
    ids.iter().copied().map(terminal).collect()
}

fn ungroup(ids: &[u32]) -> PluginCommand {
    PluginCommand::GroupAndUngroupPanes(vec![], terminals(ids), true)
}

fn highlight() -> PluginCommand {
    PluginCommand::HighlightAndUnhighlightPanes(vec![OWN], vec![])
}

fn unhighlight() -> PluginCommand {
    PluginCommand::HighlightAndUnhighlightPanes(vec![], vec![OWN])
}

fn rename() -> PluginCommand {
    PluginCommand::RenamePluginPane(PluginId::new(1), "Multiple Pane Select".into())
}

fn timeout() -> PluginCommand {
    PluginCommand::SetTimeout(FractionalSeconds::new(0.4))
}

fn timer() -> Event {
    Event::Timer(FractionalSeconds::new(0.4))
}

/// One pane list per tab. The overlay itself is in `own_tab`.
fn manifest(own_tab: Option<usize>, tabs: &[&[Marked<'_>]]) -> Event {
    let mut manifest = PaneManifest::default();
    for (position, panes) in tabs.iter().enumerate() {
        let mut panes: Vec<_> = panes
            .iter()
            .map(|(id, groups)| PaneInfo {
                id: terminal(*id),
                index_in_pane_group: groups
                    .iter()
                    .map(|(client, index)| (ClientId::new(*client), *index))
                    .collect(),
                ..Default::default()
            })
            .collect();
        if own_tab == Some(position) {
            panes.push(PaneInfo {
                id: OWN,
                ..Default::default()
            });
        }
        manifest.panes.insert(TabPosition::new(position), panes);
    }
    Event::PaneUpdate(manifest)
}

/// `count` panes marked by this client in the overlay's only tab.
fn marked(count: u32) -> Event {
    let groups: Vec<_> = (0..count).map(|index| [(1, index as usize)]).collect();
    let panes: Vec<_> = (10..).zip(groups.iter().map(|group| &group[..])).collect();
    manifest(Some(0), &[&panes])
}

fn mode(bindings: &[(&str, &[Action])]) -> ModeInfo {
    let mut mode = ModeInfo::default();
    mode.keybinds = vec![(
        mode.mode,
        bindings
            .iter()
            .map(|(key, actions)| (key.parse().unwrap(), actions.to_vec()))
            .collect(),
    )];
    mode
}

fn area(rows: usize, columns: usize, active: bool) -> TabInfo {
    TabInfo {
        active,
        display_area_rows: RowCount::new(rows),
        display_area_columns: ColumnCount::new(columns),
        ..Default::default()
    }
}

impl Overlay {
    fn open() -> Self {
        let now = Rc::new(Cell::new(Duration::ZERO));
        let (start, time) = (Instant::now(), now.clone());
        let plugin = MultipleSelect::with_clock(move || start + time.get());
        let mut overlay = Self {
            test: Harness::start(plugin, parent()).unwrap(),
            now,
        };
        assert!(MultipleSelect::pane(&BTreeMap::new()));
        overlay.expect([
            PluginCommand::Subscribe(
                [
                    EventType::Key,
                    EventType::InterceptedKeyPress,
                    EventType::ModeUpdate,
                    EventType::PaneUpdate,
                    EventType::TabUpdate,
                    EventType::Timer,
                ]
                .into(),
            ),
            PluginCommand::InterceptKeyPresses,
            PluginCommand::SetSelectable(false),
        ]);
        overlay
            .test
            .load(Self::client(), BTreeMap::new(), false)
            .unwrap();
        overlay.test.verify().unwrap();
        overlay
    }

    fn client() -> Actor {
        Actor {
            id: 1,
            generation: None,
        }
    }

    fn expect(&mut self, commands: impl IntoIterator<Item = PluginCommand>) {
        for command in commands {
            if matches!(command, PluginCommand::CloseSelf) {
                self.test
                    .expect(
                        PluginCommand::ClearKeyPressesIntercepts,
                        TypedReply::Unit(()),
                    )
                    .unwrap();
            }
            let reply = match command {
                PluginCommand::BreakPanesToNewTab(..)
                | PluginCommand::BreakPanesToTabWithIndex(..) => TypedReply::NullableTabId(None),
                _ => TypedReply::Unit(()),
            };
            self.test.expect(command, reply).unwrap();
        }
    }

    /// Deliver an event to the open overlay, which must send exactly these commands.
    fn event(
        &mut self,
        event: Event,
        redraw: bool,
        commands: impl IntoIterator<Item = PluginCommand>,
    ) {
        self.expect([PluginCommand::InterceptKeyPresses]);
        self.expect(commands);
        self.deliver(event, redraw);
    }

    fn deliver(&mut self, event: Event, redraw: bool) {
        let done = self.test.update(Self::client(), event.clone()).unwrap();
        assert_eq!(done.render_requested, redraw, "{event:?}");
        self.test.verify().unwrap();
    }

    fn press(&mut self, key: &str, commands: impl IntoIterator<Item = PluginCommand>) {
        self.event(
            Event::InterceptedKeyPress(key.parse().unwrap()),
            false,
            commands,
        );
    }

    /// Press a key whose first command the host refuses.
    fn press_refused(&mut self, key: &str, command: PluginCommand) {
        self.expect([PluginCommand::InterceptKeyPresses]);
        let command = yinz_plugin_sdk::protocol::encode_command(command).unwrap();
        self.test.expect_raw(command, Err("refused".into()));
        self.deliver(Event::InterceptedKeyPress(key.parse().unwrap()), false);
    }

    /// Nothing may reach the host once the overlay has started closing.
    fn assert_closed(&mut self) {
        for event in [
            Event::InterceptedKeyPress("b".parse().unwrap()),
            Event::InterceptedKeyPress("Esc".parse().unwrap()),
            marked(5),
            Event::ModeUpdate(mode(&[("x", &[Action::TogglePaneInGroup])])),
            Event::TabUpdate(vec![area(60, 240, true)]),
            timer(),
        ] {
            self.deliver(event, false);
        }
    }

    fn render(&mut self, rows: usize, columns: usize) -> String {
        let done = self.test.render(Self::client(), rows, columns).unwrap();
        self.test.verify().unwrap();
        let Ok(Value::Frame(frame)) = done.value else {
            panic!("missing frame: {done:?}")
        };
        frame
    }
}

fn text(label: Text, x: usize, y: usize) -> String {
    serialize_text_with_coordinates(&label, x, y, None, None)
}

fn ribbon(label: Text, x: usize, y: usize) -> String {
    serialize_ribbon_with_coordinates(&label, x, y, None, None)
}

/// A line whose `<key>` tokens are highlighted.
fn keys(line: &str, tokens: &[std::ops::Range<usize>]) -> Text {
    Text::new(line).color_indices(3, tokens.iter().cloned().flatten().collect())
}

/// The lines above the controls, unclipped, for a group of `title` panes.
fn group_lines(title: &str, x: usize, y: usize) -> String {
    text(keys(HEADER, &[0..5, 16..21]), x, y)
        + &text(Text::new(title).color_all(2), x, y + 2)
        + &text(keys(SHORTCUTS[0], &[0..3, 17..20, 30..33]), x, y + 3)
        + &text(keys(SHORTCUTS[1], &[0..3, 18..21]), x, y + 4)
        + &text(keys(SHORTCUTS[2], &[0..3, 13..16]), x, y + 5)
}

const ONE: &str = "GROUP ACTIONS (1 SELECTED PANE)";
const TWO: &str = "GROUP ACTIONS (2 SELECTED PANES)";

#[test]
fn group_actions_run_before_closing_and_ungroup_every_client() {
    // This client marked 12, 10, 21. The second client marked 11 and 10.
    let panes = || {
        manifest(
            Some(1),
            &[
                &[(10, &[(1, 1), (2, 1)]), (11, &[(2, 0)])],
                &[(12, &[(1, 0)]), (13, &[])],
                &[(21, &[(1, 2)])],
            ],
        )
    };
    let group = || terminals(&[12, 10, 21]);
    let everyone = || ungroup(&[10, 12, 21, 10, 11]);
    for (key, action) in [
        ("b", PluginCommand::BreakPanesToNewTab(group(), None, true)),
        ("s", PluginCommand::StackPanes(group())),
        ("f", PluginCommand::FloatMultiplePanes(group())),
        ("e", PluginCommand::EmbedMultiplePanes(group())),
    ] {
        let mut overlay = Overlay::open();
        overlay.event(panes(), true, [rename()]);
        overlay.press(key, [action, PluginCommand::CloseSelf, everyone()]);
        overlay.assert_closed();
    }
    let to_tab =
        |tab| PluginCommand::BreakPanesToTabWithIndex(group(), TabPosition::new(tab), true);
    for (key, action) in [
        ("c", PluginCommand::CloseMultiplePanes(group())),
        ("l", to_tab(0)),
        ("r", to_tab(2)),
    ] {
        let mut overlay = Overlay::open();
        overlay.event(panes(), true, [rename()]);
        overlay.press(key, [action, PluginCommand::CloseSelf]);
        overlay.assert_closed();
    }
    let mut overlay = Overlay::open();
    overlay.event(panes(), true, [rename()]);
    overlay.press("Esc", [everyone(), PluginCommand::CloseSelf]);
    overlay.assert_closed();
}

#[test]
fn modified_unknown_and_unintercepted_keys_do_nothing() {
    let mut overlay = Overlay::open();
    overlay.event(marked(1), true, [rename()]);
    for key in [
        "Ctrl b",
        "Alt s",
        "Shift Tab",
        "Super Esc",
        "Ctrl Alt c",
        "B",
        "x",
        "Enter",
        "Left",
        "F1",
    ] {
        overlay.press(key, []);
    }
    for key in ["b", "Esc", "Tab"] {
        overlay.event(Event::Key(key.parse().unwrap()), false, []);
    }
    overlay.event(Event::InputReceived, false, []);
}

#[test]
fn side_keys_open_a_new_tab_past_either_edge() {
    let marked: &[Marked<'_>] = &[(10, &[(1, 0)])];
    for (tabs, own, left, right) in [
        (1, 0, None, None),
        (3, 0, None, Some(1)),
        (3, 1, Some(0), Some(2)),
        (3, 2, Some(1), None),
    ] {
        for (key, target) in [("l", left), ("r", right)] {
            let mut overlay = Overlay::open();
            let mut panes = vec![marked];
            panes.resize(tabs, &[]);
            overlay.event(manifest(Some(own), &panes), true, [rename()]);
            let action = match target {
                Some(tab) => PluginCommand::BreakPanesToTabWithIndex(
                    terminals(&[10]),
                    TabPosition::new(tab),
                    true,
                ),
                None => PluginCommand::BreakPanesToNewTab(terminals(&[10]), None, true),
            };
            overlay.press(key, [action, PluginCommand::CloseSelf]);
            overlay.assert_closed();
        }
    }
    // Before the overlay's own tab is known there is no side to move to.
    let mut overlay = Overlay::open();
    overlay.press("l", []);
    overlay.event(manifest(None, &[marked]), true, [rename()]);
    overlay.press("r", []);
    overlay.press(
        "b",
        [
            PluginCommand::BreakPanesToNewTab(terminals(&[10]), None, true),
            PluginCommand::CloseSelf,
            ungroup(&[10]),
        ],
    );
}

#[test]
fn another_clients_group_keeps_the_overlay_open() {
    let mut overlay = Overlay::open();
    overlay.event(marked(2), true, [rename()]);
    let other: &[Marked<'_>] = &[(10, &[(2, 0)]), (11, &[])];
    overlay.event(manifest(Some(0), &[other]), true, [rename()]);
    for key in ["b", "l", "r", "s", "f", "e", "c"] {
        overlay.press(key, []);
    }
    assert!(overlay
        .render(20, 60)
        .contains(&Text::new(OTHER_CLIENT).color_all(2).serialize()));
    overlay.press("Esc", [ungroup(&[10]), PluginCommand::CloseSelf]);
    overlay.assert_closed();

    for (count, after_close) in [(0, vec![]), (2, vec![rename()])] {
        let mut overlay = Overlay::open();
        if count > 0 {
            overlay.event(marked(count), true, [rename()]);
        }
        overlay.event(
            marked(0),
            true,
            [PluginCommand::CloseSelf].into_iter().chain(after_close),
        );
        overlay.assert_closed();
    }
}

#[test]
fn side_keys_wait_for_the_overlays_current_tab() {
    let mut overlay = Overlay::open();
    let group: &[Marked<'_>] = &[(10, &[(1, 0)])];
    overlay.event(manifest(Some(1), &[group, &[]]), true, [rename()]);
    overlay.event(manifest(None, &[group, &[]]), true, []);
    overlay.press("l", []);
    overlay.press("r", []);
    overlay.event(manifest(Some(0), &[group, &[]]), true, []);
    overlay.press(
        "r",
        [
            PluginCommand::BreakPanesToTabWithIndex(terminals(&[10]), TabPosition::new(1), true),
            PluginCommand::CloseSelf,
        ],
    );
}

#[test]
fn highlights_are_limited_to_one_per_threshold() {
    let mut overlay = Overlay::open();
    let at = |overlay: &Overlay, ms| overlay.now.set(Duration::from_millis(ms));
    // Nothing is highlighted yet, so an early timer clears at once.
    overlay.event(timer(), false, [unhighlight()]);
    // The first group only names the pane. The overlay opening already drew attention.
    overlay.event(marked(1), true, [rename()]);
    overlay.event(marked(1), true, []);
    at(&overlay, 1_000);
    overlay.event(marked(2), true, [rename(), highlight(), timeout()]);
    at(&overlay, 1_399);
    overlay.event(timer(), false, []);
    overlay.event(marked(3), true, [rename()]);
    at(&overlay, 1_400);
    overlay.event(timer(), false, [unhighlight()]);
    overlay.event(marked(2), true, [rename(), highlight(), timeout()]);
    at(&overlay, 1_800);
    // A group that empties or starts again is not a change in an existing group.
    let other: &[Marked<'_>] = &[(10, &[(2, 0)])];
    overlay.event(manifest(Some(0), &[other]), true, [rename()]);
    overlay.event(marked(2), true, [rename()]);
    overlay.event(marked(1), true, [rename(), highlight(), timeout()]);
}

#[test]
fn tab_alternates_the_overlay_between_sides() {
    let place = |x, y, width, height| {
        PluginCommand::ChangeFloatingPanesCoordinates(vec![(
            OWN,
            FloatingPaneCoordinates {
                x: Some(Fixed(x)),
                y: Some(Fixed(y)),
                width: Some(Fixed(width)),
                height: Some(Fixed(height)),
                pinned: Some(true),
                borderless: Some(false),
            },
        )])
    };
    let mut overlay = Overlay::open();
    overlay.press("Tab", [place(0, 0, 48, 10)]);
    overlay.press("Tab", [place(2, 0, 48, 10)]);
    overlay.event(
        Event::TabUpdate(vec![area(10, 30, false), area(60, 241, true)]),
        false,
        [],
    );
    overlay.press("Tab", [place(167, 40, 72, 18)]);
    // A refused move is retried on the same side.
    overlay.press_refused("Tab", place(2, 40, 72, 18));
    overlay.press("Tab", [place(2, 40, 72, 18)]);
    // Without an active tab the last known area still applies.
    overlay.event(Event::TabUpdate(vec![area(10, 30, false)]), false, []);
    overlay.press("Tab", [place(167, 40, 72, 18)]);
    overlay.event(Event::TabUpdate(vec![area(10, 30, true)]), false, []);
    overlay.press("Tab", [place(2, 0, 48, 10)]);
    overlay.press("Tab", [place(0, 0, 48, 10)]);
}

#[test]
fn a_refused_action_keeps_the_group_for_a_retry() {
    for (key, action, ungroups) in [
        ("s", PluginCommand::StackPanes(terminals(&[10, 11])), true),
        (
            "c",
            PluginCommand::CloseMultiplePanes(terminals(&[10, 11])),
            false,
        ),
        (
            "r",
            PluginCommand::BreakPanesToNewTab(terminals(&[10, 11]), None, true),
            false,
        ),
    ] {
        let mut overlay = Overlay::open();
        overlay.event(marked(2), true, [rename()]);
        overlay.press_refused(key, action.clone());
        assert!(overlay
            .render(20, 60)
            .contains(&Text::new(TWO).color_all(2).serialize()));
        let ungroup = ungroups.then(|| ungroup(&[10, 11]));
        overlay.press(
            key,
            [action, PluginCommand::CloseSelf]
                .into_iter()
                .chain(ungroup),
        );
        overlay.assert_closed();
    }
    let mut overlay = Overlay::open();
    overlay.event(marked(1), true, [rename()]);
    overlay.press_refused("Esc", ungroup(&[10]));
    overlay.press("Esc", [ungroup(&[10]), PluginCommand::CloseSelf]);
    overlay.assert_closed();
}

#[test]
fn mode_changes_update_the_controls() {
    let toggle: &[Action] = &[Action::TogglePaneInGroup, Action::Quit];
    let follow: &[Action] = &[Action::ToggleGroupMarking];
    let mut overlay = Overlay::open();
    overlay.event(marked(1), true, [rename()]);
    // The default mode has no bindings. An equal update changes nothing.
    overlay.event(Event::ModeUpdate(ModeInfo::default()), false, []);
    assert_eq!(overlay.render(8, 41), group_lines(ONE, 0, 0));

    let key = |key: &str, action: &str| {
        Text::new(format!("<{key}> {action}")).color_range(0, 1..1 + key.chars().count())
    };
    for (bindings, controls) in [
        (
            // Modifiers shared by both keys are written once, in front.
            mode(&[("Ctrl Alt x", toggle), ("Ctrl Alt y", follow)]),
            text(Text::new("Ctrl Alt + ").color_all(0), 0, 7)
                + &ribbon(key("x", "Toggle"), 11, 7)
                + &ribbon(key("y", "Follow Focus"), 25, 7),
        ),
        (
            mode(&[("Ctrl x", toggle), ("Alt y", follow)]),
            ribbon(key("Ctrl x", "Toggle"), 0, 7) + &ribbon(key("Alt y", "Follow Focus"), 19, 7),
        ),
        (
            // Only the first matching key is shown, and only for a leading action.
            mode(&[
                ("a", &[Action::Quit, Action::TogglePaneInGroup]),
                ("F2", toggle),
                ("F3", toggle),
            ]),
            ribbon(key("F2", "Toggle"), 0, 7),
        ),
        (
            mode(&[("Alt y", follow)]),
            text(Text::new("Alt + ").color_all(0), 0, 7) + &ribbon(key("y", "Follow Focus"), 6, 7),
        ),
        (
            // Every occurrence of the key is highlighted.
            mode(&[("g", toggle)]),
            ribbon(
                Text::new("<g> Toggle").color_indices(0, vec![1, 6, 7]),
                0,
                7,
            ),
        ),
    ] {
        overlay.event(Event::ModeUpdate(bindings.clone()), true, []);
        overlay.event(Event::ModeUpdate(bindings.clone()), false, []);
        // The first bindings fill these columns exactly, so the text never moves.
        assert_eq!(
            overlay.render(8, 45),
            group_lines(ONE, 0, 0) + &controls,
            "{bindings:?}"
        );
    }
}

#[test]
fn controls_respect_the_mode_tab_groups_and_following() {
    let toggle: &[Action] = &[Action::TogglePaneInGroup];
    let follow: &[Action] = &[Action::ToggleGroupMarking];
    let mut overlay = Overlay::open();
    overlay.event(marked(1), true, [rename()]);
    let mut current = mode(&[
        ("x", &[Action::TogglePaneInGroup, Action::NewTabGroup]),
        ("z", toggle),
        ("y", follow),
    ]);
    let plain = Text::new("<y> Follow Focus").color_range(0, 1..2);
    for (following, label) in [
        (None, plain.clone()),
        (Some(false), plain.clone()),
        (Some(true), plain.selected()),
    ] {
        current.currently_marking_pane_group = following;
        let changed = following.is_some() || current != overlay.test.plugin().mode;
        overlay.event(Event::ModeUpdate(current.clone()), changed, []);
        let frame = overlay.render(20, 60);
        assert!(
            frame.contains(&label.serialize()),
            "{following:?}: {frame:?}"
        );
        assert!(frame.contains(&Text::new("<x> Toggle").color_range(0, 1..2).serialize()));
    }
    // With tab groups disabled, a key that also needs them is not offered.
    current.tab_groups = Some(false);
    overlay.event(Event::ModeUpdate(current.clone()), true, []);
    let frame = overlay.render(20, 60);
    assert!(frame.contains(&Text::new("<z> Toggle").color_range(0, 1..2).serialize()));
    // Bindings of another mode do not apply.
    current.mode = yinz_plugin_sdk::types::data::InputMode::Locked;
    overlay.event(Event::ModeUpdate(current), true, []);
    let frame = overlay.render(20, 60);
    assert!(!frame.contains("ribbon"), "{frame:?}");
}

#[test]
fn width_grows_until_a_resize() {
    let long: &[(&str, &[Action])] = &[
        ("Ctrl PageDown", &[Action::TogglePaneInGroup]),
        ("Alt PageUp", &[Action::ToggleGroupMarking]),
    ];
    let mut overlay = Overlay::open();
    overlay.event(marked(1), true, [rename()]);
    let narrow = (60 - 41) / 2;
    assert_eq!(overlay.render(20, 60), group_lines(ONE, narrow, 6));
    // <Ctrl PgDn> Toggle and <Alt PgUp> Follow Focus, with their decoration.
    let wide = (60 - (18 + 4 + 23 + 4)) / 2;
    overlay.event(Event::ModeUpdate(mode(long)), true, []);
    assert!(overlay
        .render(20, 60)
        .starts_with(&group_lines(ONE, wide, 6)));
    // Losing the controls does not shift the text back.
    overlay.event(Event::ModeUpdate(ModeInfo::default()), true, []);
    assert_eq!(overlay.render(20, 60), group_lines(ONE, wide, 6));
    for (rows, columns) in [(21, 60), (20, 61)] {
        let x = (columns - 41) / 2;
        assert_eq!(overlay.render(rows, columns), group_lines(ONE, x, 6));
    }
}

#[test]
fn the_group_view_is_clipped_at_the_pane_edge() {
    let toggle: &[Action] = &[Action::TogglePaneInGroup];
    let follow: &[Action] = &[Action::ToggleGroupMarking];
    let mut overlay = Overlay::open();
    overlay.event(marked(1), true, [rename()]);
    overlay.event(
        Event::ModeUpdate(mode(&[("Alt p", toggle), ("Alt 雪", follow)])),
        true,
        [],
    );
    let lines = |header, title: &str, first, second, third| {
        text(header, 0, 0)
            + &text(Text::new(title).color_all(2), 0, 2)
            + &text(first, 0, 3)
            + &text(second, 0, 4)
            + &text(third, 0, 5)
    };
    let modifier = text(Text::new("Alt + ").color_all(0), 0, 7);
    let toggle = ribbon(Text::new("<p> Toggle").color_range(0, 1..2), 6, 7);
    // At 26 columns the follow ribbon has two columns for text. The wide key needs a third.
    assert_eq!(
        overlay.render(8, 26),
        lines(
            keys("<ESC> - cancel, <TAB> - mo", &[0..5, 16..21]),
            "GROUP ACTIONS (1 SELECTED ",
            keys("<b> - break out, <s> - sta", &[0..3, 17..20]),
            keys("<l> - break left, <r> - br", &[0..3, 18..21]),
            keys("<e> - embed, <f> - float", &[0..3, 13..16]),
        ) + &modifier
            + &toggle
            + &ribbon(Text::new("<").color_indices(0, vec![]), 20, 7)
    );
    // One more column fits it.
    assert!(overlay
        .render(8, 27)
        .ends_with(&ribbon(Text::new("<雪").color_range(0, 1..2), 20, 7)));
    // With no column left beside its decoration, a ribbon is left out.
    assert!(overlay.render(8, 24).ends_with(&toggle));
    assert!(overlay.render(8, 10).ends_with(&modifier));
    // Rows below the pane are left out, so the cancel hint cannot scroll away.
    assert!(!overlay.render(7, 60).contains("ribbon"));
    assert_eq!(
        overlay.render(2, 5),
        text(Text::new("<ESC>").color_range(3, 0..5), 0, 0)
    );
    for (rows, columns) in [(0, 0), (0, 40), (10, 0)] {
        assert_eq!(overlay.render(rows, columns), "", "{rows}x{columns}");
    }
}

#[test]
fn an_arrow_key_keeps_its_original_gap() {
    let mut overlay = Overlay::open();
    overlay.event(marked(1), true, [rename()]);
    let bindings = mode(&[
        ("Ctrl Left", &[Action::TogglePaneInGroup]),
        ("Alt y", &[Action::ToggleGroupMarking]),
    ]);
    overlay.event(Event::ModeUpdate(bindings), true, []);
    let follow = |label: &str| {
        ribbon(Text::new("<Ctrl ←> Toggle").color_range(0, 1..7), 0, 7)
            + &ribbon(Text::new(label).color_range(0, 1..6), 21, 7)
    };
    assert!(overlay.render(8, 41).ends_with(&follow("<Alt y> Follow F")));
    assert!(overlay.render(8, 34).ends_with(&follow("<Alt y> F")));
}

#[test]
fn the_empty_view_is_clipped_at_the_pane_edge() {
    let mut overlay = Overlay::open();
    let close = Text::new(CLOSE_HINT).color_range(3, 0..5);
    let label = Text::new(OTHER_CLIENT).color_all(2);
    assert_eq!(
        overlay.render(12, 34),
        text(label, 1, 6) + &text(close.clone(), 10, 8)
    );
    // Row 4, where the label used to wrap, stays blank.
    let clipped = Text::new("PANES SELECTED FOR O").color_all(2);
    assert_eq!(
        overlay.render(6, 20),
        text(clipped, 0, 3) + &text(close, 3, 5)
    );
    assert_eq!(
        overlay.render(3, 5),
        text(Text::new("PANES").color_all(2), 0, 1)
    );
    assert_eq!(overlay.render(0, 0), "");
}
