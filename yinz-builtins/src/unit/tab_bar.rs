use super::*;
use std::collections::BTreeSet;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    types::{
        data::{ClientId, KeyWithModifier, KeybindsVec, StyledText},
        internal_ids::SessionName,
        multiplayer::ColorSlot,
    },
    v1::{Operation, Retire, Value},
    Actor, TypedReply,
};

#[path = "tab_bar/fixed_edges.rs"]
mod fixed_edges;
#[path = "tab_bar/over_ssh.rs"]
mod over_ssh;

const CLIENT: Actor = Actor {
    id: 1,
    generation: None,
};
const ARROW: char = '\u{e0b0}';

/// One terminal column: its character, or a space after a wide one, and its style.
type Cell = (char, String);

struct Bar(Harness<TabBar>);

impl Bar {
    fn new() -> Self {
        Self::on("host")
    }

    fn on(hostname: &str) -> Self {
        Self::with_plugin(hostname, TabBar::default())
    }
    fn with_plugin(hostname: &str, plugin: TabBar) -> Self {
        let bundled = plugin.report_layout;
        let mut bar = Harness::start(plugin, parent()).unwrap();
        bar.expect_raw(
            serde_json::json!("GetPluginIds"),
            Ok(
                serde_json::json!({"plugin_id": 0, "yinz_pid": 1, "initial_cwd": "/",
                "client_id": 0, "hostname": hostname, "host_id": "test"}),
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
                .into_iter()
                .chain(bundled.then_some(EventType::CustomMessage))
                .collect(),
            ),
        ] {
            bar.expect(command, TypedReply::Unit(())).unwrap();
        }
        assert!(bar.load(CLIENT, BTreeMap::new(), false).unwrap().loaded);
        bar.verify().unwrap();
        Self(bar)
    }

    /// Delivers an event, which must send only the scripted commands. Returns whether the bar
    /// asked to be drawn again.
    fn event(&mut self, event: Event) -> bool {
        let done = self.0.update(CLIENT, event).unwrap();
        self.0.verify().unwrap();
        done.render_requested
    }

    fn tabs(&mut self, tabs: &[TabInfo]) -> bool {
        self.event(Event::TabUpdate(tabs.to_vec()))
    }

    fn mode(&mut self, mode: &ModeInfo) -> bool {
        self.event(Event::ModeUpdate(mode.clone()))
    }

    fn hint(&mut self, columns: usize, text: &str) {
        let hint = StyledText {
            text: text.into(),
            // Out-of-range indices are ignored.
            indices: vec![vec![0, 1000], vec![], vec![], vec![], vec![2]],
        };
        self.0
            .expect(
                PluginCommand::SetTimeout(FractionalSeconds::new(5.0)),
                TypedReply::Unit(()),
            )
            .unwrap();
        self.event(Event::HintText([(columns, hint)].into()));
    }

    fn timer(&mut self) -> bool {
        self.event(Event::Timer(FractionalSeconds::new(5.0)))
    }

    fn hover(&mut self, (row, column): (usize, usize)) -> bool {
        self.event(Event::Mouse(Mouse::Hover(row as isize, column)))
    }

    fn click(&mut self, at: (usize, usize), command: PluginCommand) {
        self.sends(Mouse::LeftClick(at.0 as isize, at.1), command);
    }

    fn click_does_nothing(&mut self, (row, column): (usize, usize)) {
        self.event(Event::Mouse(Mouse::LeftClick(row as isize, column)));
    }

    fn sends(&mut self, mouse: Mouse, command: PluginCommand) {
        let reply = match command {
            PluginCommand::NewTab { .. } => TypedReply::NullableTabId(None),
            _ => TypedReply::Unit(()),
        };
        self.0.expect(command, reply).unwrap();
        self.event(Event::Mouse(mouse));
    }

    fn raw(&mut self, rows: usize, columns: usize) -> String {
        let done = self.0.render(CLIENT, rows, columns).unwrap();
        self.0.verify().unwrap();
        let Ok(Value::Frame(frame)) = done.value else {
            panic!("missing frame: {done:?}")
        };
        frame
    }

    fn cells(&mut self, rows: usize, columns: usize) -> Vec<Vec<Cell>> {
        let frame = self.raw(rows, columns);
        if frame.is_empty() {
            return vec![];
        }
        let arrow = edge(&self.0.plugin().mode);
        frame.split("\r\n").map(|row| cells(row, arrow)).collect()
    }

    fn render(&mut self, rows: usize, columns: usize) -> Vec<String> {
        let rows = self.cells(rows, columns);
        rows.iter().map(|row| text(row)).collect()
    }

    /// Where the last frame drew a target.
    fn at(&self, target: Target) -> (usize, Range<usize>) {
        let region = self
            .regions()
            .iter()
            .find(|region| region.target == target)
            .unwrap_or_else(|| panic!("{target:?} is not drawn"));
        (region.row, region.columns.clone())
    }

    fn start(&self, target: Target) -> (usize, usize) {
        let (row, columns) = self.at(target);
        (row, columns.start)
    }

    fn drawn(&self, target: Target) -> bool {
        let mut regions = self.regions().iter();
        regions.any(|region| region.target == target)
    }

    /// The rows and columns that open the session list.
    fn host_name(&self) -> Vec<(usize, Range<usize>)> {
        let regions = self.regions().iter();
        regions
            .filter(|region| region.target == Target::HostName)
            .map(|region| (region.row, region.columns.clone()))
            .collect()
    }

    /// What `CLIENT` was shown last.
    fn regions(&self) -> &[Region] {
        let regions = self.0.plugin().regions.get(&viewer(&CLIENT));
        regions.map_or(&[], Vec::as_slice)
    }
}

/// Places characters the way the terminal does: one at a time, each at its own width.
/// The SSH mark as [`cells`] has it: the icon, its second column and the blank after it.
const SSH_ICON: &str = "🌐  ";

fn cells(row: &str, arrow: &str) -> Vec<Cell> {
    let mut cells = vec![];
    let mut rest = row;
    let mut style = String::new();
    let mut place = |text: &str, style: &str| {
        for character in text.chars() {
            for column in 0..width(&character.to_string()) {
                cells.push((if column == 0 { character } else { ' ' }, style.to_owned()));
            }
        }
    };
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("\x1b[") {
            let end = after.find(['m', 'K']).unwrap();
            if after.as_bytes()[end] == b'm' {
                style = after[..end].to_owned();
            }
            rest = &after[end + 1..];
        } else if let Some(after) = rest.strip_prefix("\x1bPy") {
            let (component, after) = after.split_once("\x1b\\").unwrap();
            for field in component.split(';').skip(1) {
                let (marks, bytes) = field.rsplit_once('$').unwrap_or(("", field));
                let bytes = bytes.trim_start_matches(['x', 'z', 'd', '|']).split(',');
                let bytes = bytes.filter(|byte| !byte.is_empty());
                let text = bytes.map(|byte| byte.parse().unwrap()).collect();
                let text = String::from_utf8(text).unwrap();
                if component.starts_with("ribbon;") {
                    place(&format!("{arrow} {text} {arrow}"), marks);
                } else {
                    place(&text, marks);
                }
            }
            rest = after;
        } else {
            let end = rest.find('\x1b').unwrap_or(rest.len());
            place(&rest[..end], &style);
            rest = &rest[end..];
        }
    }
    cells
}

fn text(cells: &[Cell]) -> String {
    cells.iter().map(|(character, _)| character).collect()
}

fn tab(position: usize, name: &str, active: bool) -> TabInfo {
    TabInfo {
        position: TabPosition::new(position),
        name: name.into(),
        active,
        ..Default::default()
    }
}

fn grouped(tab: TabInfo, id: u32, name: &str) -> TabInfo {
    TabInfo {
        group: Some(TabGroupInfo {
            id,
            name: name.into(),
        }),
        ..tab
    }
}

/// `arrow_fonts` is set by clients whose fonts lack the arrows.
fn mode(arrow_fonts: bool) -> ModeInfo {
    let mut mode = ModeInfo::default();
    mode.capabilities.arrow_fonts = arrow_fonts;
    mode
}

fn nested(mut mode: ModeInfo) -> ModeInfo {
    mode.session_name = Some(SessionName::from("child"));
    mode.session_ancestry = vec![SessionName::from("parent")];
    mode.host_fullscreen = Some(true);
    mode
}

fn swap_keybinds() -> KeybindsVec {
    let bind = |key: &str, action| (key.parse::<KeyWithModifier>().unwrap(), vec![action]);
    vec![(
        InputMode::Normal,
        vec![
            bind("Alt [", Action::PreviousSwapLayout),
            bind("Alt ]", Action::NextSwapLayout),
        ],
    )]
}

fn switch(number: u32) -> PluginCommand {
    PluginCommand::SwitchTabTo(TabNumber::new(number))
}

fn run(action: Action) -> PluginCommand {
    PluginCommand::RunAction(action, BTreeMap::new())
}

const NEW_TAB: PluginCommand = PluginCommand::NewTab {
    name: None,
    cwd: None,
};

/// A frame without its button marks, which change neither text nor colors.
fn unmarked(frame: &str) -> String {
    let mut pieces = frame.split("\x1b[=");
    let mut plain = pieces.next().unwrap_or_default().to_owned();
    for piece in pieces {
        plain.push_str(piece.split_once('m').unwrap().1);
    }
    plain
}

/// The mark and text of each marked face in a row.
fn faces(row: &str) -> Vec<(&str, String)> {
    row.split("\x1b[=")
        .skip(1)
        .map(|piece| piece.split_once('m').unwrap())
        .filter(|(mark, _)| *mark != "0")
        .map(|(mark, face)| (mark, yinz_plugin_sdk::types::text::sanitize(face)))
        .collect()
}

// Fingerprints of the raw ANSI frames before cutout support.
fn fingerprint(frame: &str) -> u64 {
    frame.bytes().fold(0xcbf29ce484222325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    })
}

/// A cutout that crosses several rows.
fn tall_cutout(start: usize, end: usize, rows: usize) -> ModeInfo {
    let mut mode = cutout(start, end);
    mode.top_cutout = Some(CutoutColumns { start, end, rows });
    mode
}

fn cutout(start: usize, end: usize) -> ModeInfo {
    let mut mode = mode(true);
    mode.session_name = Some(SessionName::from("s"));
    mode.top_cutout = Some(yinz_plugin_sdk::types::data::CutoutColumns {
        start,
        end,
        rows: 1,
    });
    mode
}

#[test]
fn tab_bar_flows_its_parts_around_a_top_row_cutout() {
    let mut bar = Bar::new();
    let mut plain = cutout(30, 50);
    plain.top_cutout = None;
    bar.mode(&plain);
    let names = ["alpha", "bravo", "charlie", "delta", "echo"];
    bar.tabs(
        &names
            .iter()
            .enumerate()
            .map(|(i, name)| tab(i, name, i == 0))
            .collect::<Vec<_>>(),
    );
    bar.hint(4, "HINT");
    let original = bar.raw(1, 100);
    assert_eq!(fingerprint(&unmarked(&original)), 17995623865387972878);
    assert_eq!(bar.render(1, 100)[0].find("HINT"), Some(95));
    bar.mode(&cutout(30, 50));
    let row = &bar.render(1, 100)[0];
    assert!(row[30..50].trim().is_empty());
    for name in names {
        let at = row.find(name).unwrap();
        assert!(at + name.len() <= 30 || at >= 50);
    }
    assert!(row.find("bravo").unwrap() < 30);
    assert!(row.find("charlie").unwrap() >= 50);
    assert_eq!(row.find("HINT"), Some(95));
    bar.click((0, row.find("bravo").unwrap()), switch(2));
    bar.click((0, row.find("echo").unwrap()), switch(5));
    for col in 30..50 {
        bar.click_does_nothing((0, col));
    }
    bar.click((0, row.find('+').unwrap()), NEW_TAB);
    for (start, end) in [(0, 20), (90, 140), (5, 6)] {
        bar.mode(&cutout(start, end));
        for width in [1, 10, 25, 40, 100] {
            let rows = bar.cells(1, width);
            let cells = rows.first().map_or(&[][..], Vec::as_slice);
            assert!(cells.len() < width);
            assert!(cells.iter().take(end).skip(start).all(|c| c.0 == ' '));
            if start == 0 && width <= end {
                assert!(bar.regions().iter().all(|region| region.columns.is_empty()));
            }
        }
    }
    bar.mode(&cutout(90, 140));
    assert_eq!(bar.render(1, 100)[0].find("HINT"), Some(86));
    bar.mode(&plain);
    assert_eq!(bar.raw(1, 100), original);
}

#[test]
fn cutout_retry_keeps_the_active_name_and_flag_on_the_wider_side() {
    let mut bar = Bar::on("host");
    for (cols, expected) in [(21, " A (SYNC)"), (27, " A (FULLSCREEN)")] {
        let mut active = tab(0, "A", true);
        active.is_sync_panes_active = cols == 21;
        active.is_fullscreen_active = cols == 27;
        bar.tabs(&[active]);
        let start = expected.len();
        let end = cols - 2;
        bar.mode(&cutout(start, end));
        assert_eq!(bar.render(1, cols)[0], expected);
        assert_eq!(bar.at(Target::Tab(0)), (0, 0..start));
        for col in start..end {
            bar.click_does_nothing((0, col));
        }
    }
}

#[test]
fn top_row_cutout_applies_to_groups_only() {
    let mut bar = Bar::new();
    let mut plain = cutout(12, 30);
    plain.top_cutout = None;
    bar.mode(&plain);
    bar.tabs(&[
        grouped(tab(0, "first", true), 0, "Project"),
        grouped(tab(1, "second", false), 1, "Other"),
    ]);
    let original = bar.raw(2, 100);
    assert_eq!(fingerprint(&unmarked(&original)), 6152978277530256148);
    bar.mode(&cutout(12, 30));
    let rows = bar.render(2, 100);
    assert!(rows[0][12..30].trim().is_empty());
    assert!(rows[0].find("Project").unwrap() >= 30);
    assert_eq!(bar.raw(2, 100).lines().nth(1), original.lines().nth(1));
    bar.click_does_nothing((0, 12));
    bar.click(bar.start(Target::NewGroup), run(Action::NewTabGroup));
    bar.click(bar.start(Target::NewTab), NEW_TAB);
    bar.mode(&plain);
    assert_eq!(bar.raw(2, 100), original);
}

#[test]
fn tab_bar_starts_empty_then_handles_hints_frames_and_input() {
    let mut bar = Bar::new();
    assert!(bar.render(1, 80).is_empty());
    assert!(bar.tabs(&[tab(0, "main", true)]));
    // A new layout can transiently have no selection. Keep the last usable bar.
    let visible = bar.render(1, 80);
    for transitional in [vec![], vec![tab(0, "in progress", false)]] {
        assert!(!bar.tabs(&transitional));
        assert_eq!(bar.render(1, 80), visible);
    }
    let shows = |bar: &mut Bar, text: &str| bar.render(1, 80)[0].contains(text);
    bar.hint(8, "hint-one");
    assert!(shows(&mut bar, "hint-one"));
    bar.hint(8, "hint-two");
    // The first hint's timer leaves its replacement alone.
    assert!(!bar.timer());
    assert!(shows(&mut bar, "hint-two"));
    assert!(bar.timer());
    assert!(!shows(&mut bar, "hint-two"));
    bar.hint(8, "hint-one");
    for (style, visible) in [
        (PaneFrameStyle::Full, false),
        (PaneFrameStyle::Titles, true),
    ] {
        bar.mode(&ModeInfo {
            pane_frame_style: Some(style),
            ..Default::default()
        });
        assert_eq!(shows(&mut bar, "hint-one"), visible, "{style:?}");
    }
    assert!(bar.event(Event::InputReceived));
    assert!(!shows(&mut bar, "hint-one"));
    assert!(!bar.event(Event::InputReceived));
}

#[test]
fn tab_bar_scrolls_to_the_same_tabs_before_and_after_the_first_update() {
    let mut bar = Bar::new();
    bar.sends(Mouse::ScrollUp(1), switch(0));
    bar.sends(Mouse::ScrollDown(1), switch(1));
    bar.tabs(&[tab(0, "main", true), tab(1, "other", false)]);
    bar.sends(Mouse::ScrollUp(1), switch(2));
    bar.sends(Mouse::ScrollDown(1), switch(1));
}

#[test]
fn tab_bar_only_the_first_tab_below_a_visible_group_row_has_a_flat_left_edge() {
    let mut bar = Bar::new();
    for (arrow_fonts, active, multiplayer) in (0..8).map(|i| (i & 1 == 1, i >> 1 & 1, i >> 2 == 1))
    {
        let mut mode = mode(arrow_fonts);
        let colors = &mut mode.style.colors;
        colors.text_unselected.background = PaletteColor::EightBit(1);
        colors.ribbon_unselected.background = PaletteColor::EightBit(2);
        colors.ribbon_selected.background = PaletteColor::EightBit(3);
        let mut tabs = vec![
            tab(0, "main", active == 0),
            tab(1, "other", active == 1),
            grouped(tab(2, "hidden", false), 1, "Other"),
        ];
        if multiplayer {
            for tab in &mut tabs {
                tab.other_focused_clients = vec![ClientId::new(1)];
            }
        }
        for (groups_enabled, count, rows) in [
            (true, 3, 1),
            (true, 3, 2),
            (true, 2, 1),
            (true, 2, 2),
            (false, 3, 1),
            (false, 3, 2),
        ] {
            mode.tab_groups = Some(groups_enabled);
            bar.mode(&mode);
            bar.tabs(&tabs[..count]);
            let frame = bar.cells(rows, 120);
            let group_row = groups_enabled && count == 3 && rows == 2;
            assert_eq!(frame.len(), 1 + usize::from(group_row));
            let edges = |bar: &Bar, target| {
                let (row, columns) = bar.at(target);
                let tile = &frame[row][columns];
                (tile[0].clone(), tile.last().unwrap().clone())
            };
            if arrow_fonts {
                assert!(!frame.iter().any(|row| text(row).contains(ARROW)));
                continue;
            }
            let arrow = |fg, bg| (ARROW, format!("38;5;{fg};48;5;{bg}"));
            for index in 0..2 {
                let background = if index == active { 3 } else { 2 };
                let outer = if index == 0 && group_row {
                    background
                } else {
                    1
                };
                assert_eq!(
                    edges(&bar, Target::Tab(index)),
                    (arrow(outer, background), arrow(background, 1))
                );
            }
            assert_eq!(edges(&bar, Target::NewTab), (arrow(1, 2), arrow(2, 1)));
            if group_row {
                assert_eq!(edges(&bar, Target::Group(0)), (arrow(1, 3), arrow(3, 1)));
            }
        }
        for columns in [0, 1, 10, 20] {
            bar.render(1, columns);
        }
    }
}

#[test]
fn tab_bar_mouse_targets_visible_tabs_button_and_breadcrumb() {
    let mut bar = Bar::new();
    bar.mode(&nested(mode(false)));
    bar.tabs(&[tab(0, "main", true), tab(1, "other", false)]);
    bar.render(1, 120);
    let other = bar.start(Target::Tab(1));
    assert!(bar.hover(other));
    assert!(!bar.hover(other));
    bar.click(other, switch(2));
    bar.click(bar.start(Target::NewTab), NEW_TAB);
    bar.click(
        bar.start(Target::HostSession),
        PluginCommand::FocusHostSession,
    );
    bar.click_does_nothing(bar.start(Target::Tab(0)));
    bar.sends(Mouse::ScrollUp(1), switch(2));
    bar.sends(Mouse::ScrollDown(1), switch(1));
}

/// The terminal places each code point by itself, so a joined emoji fills more columns than its
/// text width. The targets follow the terminal.
#[test]
fn tab_bar_pointer_targets_end_exactly_where_wide_and_combining_text_does() {
    let mut bar = Bar::new();
    bar.mode(&nested(mode(true)));
    let names = ["界", "e\u{301}x", "👩\u{200d}💻", "main"];
    let mut tabs: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(index, name)| grouped(tab(index + 1, name, index == 3), 7, "工程e\u{301}"))
        .collect();
    tabs.insert(0, grouped(tab(0, "away", false), 2, "界"));
    bar.tabs(&tabs);
    let frame = bar.render(2, 120);
    assert!(
        frame[0].starts_with(" host (parent ▸ child)  界   工 程 e  + "),
        "{frame:?}"
    );
    assert!(
        frame[1].starts_with(" 界   ex  👩 💻   main  + "),
        "{frame:?}"
    );
    let expected = [
        (0, 0..6, Target::HostName),
        (0, 6..16, Target::HostSession),
        (0, 23..27, Target::Group(0)),
        (0, 27..34, Target::Group(1)),
        (0, 34..37, Target::NewGroup),
        (1, 0..4, Target::Tab(0)),
        (1, 4..8, Target::Tab(1)),
        (1, 8..14, Target::Tab(2)),
        (1, 14..20, Target::Tab(3)),
        (1, 20..23, Target::NewTab),
    ];
    let command = |target| match target {
        Target::HostName => Some(run(Action::OpenSessions)),
        Target::HostSession => Some(PluginCommand::FocusHostSession),
        Target::Connection => None,
        Target::Group(0) => Some(run(Action::SwitchTabGroup { id: 2 })),
        Target::Group(_) => Some(run(Action::SwitchTabGroup { id: 7 })),
        Target::NewGroup => Some(run(Action::NewTabGroup)),
        Target::Tab(3) => None,
        Target::Tab(index) => Some(switch(index as u32 + 2)),
        Target::NewTab => Some(NEW_TAB),
    };
    for (row, columns, target) in &expected {
        assert_eq!(bar.at(*target), (*row, columns.clone()), "{target:?}");
    }
    // Click every column, including the ones just outside a target, and one row past the bar.
    for row in 0..3 {
        for column in 0..60 {
            let hit = expected
                .iter()
                .find(|(at, columns, _)| *at == row && columns.contains(&column));
            match hit.and_then(|(_, _, target)| command(*target)) {
                Some(command) => bar.click((row, column), command),
                None => bar.click_does_nothing((row, column)),
            }
        }
    }
    bar.event(Event::Mouse(Mouse::LeftClick(-1, 4)));
}

/// A joined emoji fills more columns than its text width. What fits has to leave room for them, or
/// the row wraps.
#[test]
fn tab_bar_fits_joined_emoji_by_the_columns_the_terminal_fills() {
    let emoji = "👩\u{200d}💻";
    let mut bar = Bar::new();
    bar.mode(&mode(true));
    bar.tabs(&[tab(0, emoji, false), tab(1, "main", true)]);
    // " host " and both tabs fill 6 + 6 + 6 columns, the button fills 3 and one stays free.
    for (columns, row) in [
        (22, " host  👩 💻   main  + "),
        (21, " host  👩 💻   main "),
        (19, " host  👩 💻   main "),
        // The overflow marker for the emoji tab needs as much room as the tab.
        (18, " host  👩 💻   ma… "),
        (16, " h…  👩 💻   ma… "),
        (12, " 👩 💻   ma… "),
        // It no longer fits beside the shortest active name.
        (11, " ho…  ma… "),
    ] {
        let drawn = bar.render(1, columns).remove(0);
        assert_eq!(drawn.replace('\u{200d}', ""), row, "{columns}");
        assert_eq!(bar.drawn(Target::NewTab), row.contains('+'), "{columns}");
    }
    // Both rows, the session name and the group and tab name budgets.
    let mut session = mode(true);
    session.session_name = Some(SessionName::from(emoji));
    bar.mode(&session);
    let long = emoji.repeat(6);
    for groups in [1, 2] {
        bar.tabs(&[
            grouped(tab(0, &long, true), 0, &long),
            grouped(tab(1, emoji, false), groups - 1, &long),
        ]);
        for columns in 1..80 {
            for row in bar.render(2, columns) {
                let filled = row.chars().count();
                assert!(filled < columns, "{filled} of {columns}: {row}");
            }
            let regions = bar.regions();
            assert!(regions.iter().all(|region| region.columns.end < columns));
        }
    }
    assert_eq!(ellipsize(emoji, 4), emoji);
    assert_eq!(ellipsize(emoji, 3), "👩…");
    // Some emoji fill fewer columns than their text width, which then decides.
    assert_eq!(ellipsize("❤\u{fe0f}", 1), "…");
}

/// Hidden tiles keep their markers as long as one fits: the plus button and the status go first, then
/// one of two markers, then the session name, most of the active name and the host name.
#[test]
fn overflow_markers_use_the_unselected_ribbon_colors_on_both_sides() {
    let mut bar = Bar::new();
    let mut info = mode(false);
    let ink = PaletteColor::EightBit(231);
    let paper = PaletteColor::EightBit(37);
    info.style.colors.ribbon_unselected.base = ink;
    info.style.colors.ribbon_unselected.background = paper;
    info.style.colors.text_unselected.background = PaletteColor::EightBit(22);
    bar.mode(&info);
    let tabs: Vec<_> = (0..11).map(|i| tab(i, "Project", i == 5)).collect();
    bar.tabs(&tabs);
    let row = bar.cells(1, 48).remove(0);
    for arrow in ['←', '→'] {
        let expected = cells(
            &paint_ansi(&arrow.to_string(), Some(ink), Some(paper), "1"),
            &ARROW.to_string(),
        );
        assert!(
            row.contains(&expected[0]),
            "expected {expected:?} in {row:?}"
        );
    }
}

#[test]
fn tab_bar_marks_hidden_tabs_and_groups_whenever_a_marker_fits() {
    let mut bar = Bar::on("zeus");
    let mut info = mode(true);
    info.session_name = Some(SessionName::from("mouse1"));
    bar.mode(&info);
    bar.event(Event::InitialKeybinds(swap_keybinds()));
    let mut tabs: Vec<_> = ["[0] zero", "[1] one", "[2] two", "[3] three"]
        .iter()
        .enumerate()
        .map(|(index, name)| tab(index, name, index == 2))
        .collect();
    tabs[2].active_swap_layout_name = Some("base".into());
    let project = |index: usize, id, name| {
        let mut tab = grouped(tabs[index].clone(), id, name);
        tab.position = TabPosition::new(id as usize);
        tab
    };
    let groups = [project(0, 0, "Default"), project(2, 1, "Group 1")];
    let switch_group = |id| run(Action::SwitchTabGroup { id });
    info.capabilities.arrow_fonts = false;
    bar.mode(&info);
    for (tabs, rows, expected) in [
        (
            &tabs[..],
            1,
            [
                // The status makes way for a marker. The plus button already has.
                (
                    61,
                    " zeus (mouse1) | ← +2 || [2] two || +1 → | Alt <[]> | BASE |",
                ),
                (
                    60,
                    " zeus (mouse1) | ← +1 || [1] one || [2] two || [3] three |",
                ),
                (43, " zeus (mouse1) | ← +2 || [2] two || +1 → |"),
                // Both markers do not fit.
                (42, " zeus (mouse1) | ← +2 || [2] two |"),
                (34, " zeus | ← +2 || [2] two || +1 → |"),
                (24, " zeus | ← +2 || [2] … |"),
                (21, " ze… | ← +2 || [2… |"),
                (16, "| ← +2 || [2… |"),
                // The active tab wins.
                (15, " zeus | [2]… |"),
            ]
            .as_slice(),
        ),
        (
            &groups[..],
            2,
            &[
                (54, " zeus (mouse1) | ← +1 || Group 1 |  Alt <[]> | BASE |"),
                (51, " zeus (mouse1) | Default || Group 1 || + |"),
                (35, " zeus (mouse1) | ← +1 || Group 1 |"),
                (33, " zeus | Default || Group 1 |"),
                (28, " zeus | ← +1 || Group 1 |"),
                (16, "| ← +1 || Gr… |"),
                (15, " zeus | Gro… |"),
            ],
        ),
    ] {
        bar.tabs(tabs);
        for (columns, row) in expected {
            let drawn = bar.render(rows, *columns).remove(0);
            assert_eq!(drawn.replace(ARROW, "|"), *row, "{columns}");
        }
    }
    for arrow_fonts in [false, true] {
        info.capabilities.arrow_fonts = arrow_fonts;
        bar.mode(&info);
        let arrows = if arrow_fonts { 0 } else { 2 };
        for (tabs, rows) in [(&tabs[..], 1), (&groups[..], 2)] {
            let (names, active): (&[&str], _) = if rows == 1 {
                (&["[0]", "[1]", "[2", "[3]"], 2)
            } else {
                (&["Default", "Gr"], 1)
            };
            bar.tabs(tabs);
            for columns in 1..=100 {
                let row = bar.render(rows, columns).remove(0);
                let what = format!("{columns}: {row}");
                let hidden = |range: Range<usize>| {
                    names[range]
                        .iter()
                        .filter(|name| !row.contains(**name))
                        .count()
                };
                let (left, right) = (hidden(0..active), hidden(active + 1..names.len()));
                let left_marker = row.contains(&format!("← +{left} "));
                let right_marker = row.contains(&format!("+{right} →"));
                assert_eq!(left_marker, row.contains('←'), "{what}");
                assert_eq!(right_marker, row.contains('→'), "{what}");
                let missing = (left > 0 && !left_marker) || (right > 0 && !right_marker);
                // A marker and the active tile with three columns of its name.
                if left + right > 0 && columns > 6 + arrows + 5 + arrows {
                    assert!(left_marker || right_marker, "{what}");
                }
                if missing {
                    assert!(!row.contains(" + ") && !row.contains("BASE"), "{what}");
                }
                for (shown, sign, index) in [
                    (left_marker, "←", left.wrapping_sub(1)),
                    (right_marker, "→", names.len() - right),
                ] {
                    if !shown {
                        continue;
                    }
                    let at = row.chars().position(|c| sign.contains(c)).unwrap();
                    let command = if rows == 1 {
                        switch(index as u32 + 1)
                    } else {
                        switch_group(index as u32)
                    };
                    bar.click((0, at), command);
                }
            }
        }
    }
}

/// The flags of a fullscreen or synced tab take no room from the last columns of its name. The markers
/// and the session name give way first.
#[test]
fn tab_bar_keeps_part_of_the_active_name_beside_its_flags() {
    let mut bar = Bar::on("zeus");
    let mut tabs: Vec<_> = ["editor", "server", "logs", "tests"]
        .iter()
        .enumerate()
        .map(|(index, name)| tab(index, name, index == 1))
        .collect();
    let mut info = mode(false);
    for (session, fullscreen, count, expected) in [
        (
            "mouse1",
            true,
            4,
            [
                (55, " zeus (mouse1) | ← +1 || server (FULLSCREEN) || +2 → |"),
                (52, " zeus (mouse1) | ← +1 || se… (FULLSCREEN) || +2 → |"),
                // Both markers do not fit beside the shortest name.
                (51, " zeus (mouse1) | ← +1 || server (FULLSCREEN) |"),
                (50, " zeus (mouse1) | ← +1 || server (FULLSCREEN) |"),
                (49, " zeus (mouse1) | ← +1 || server (FULLSCREEN) |"),
                (44, " zeus (mouse1) | ← +1 || se… (FULLSCREEN) |"),
                (43, " zeus | ← +1 || se… (FULLSCREEN) || +2 → |"),
                (42, " zeus | ← +1 || server (FULLSCREEN) |"),
                (41, " zeus | ← +1 || server (FULLSCREEN) |"),
                (35, " zeus | ← +1 || se… (FULLSCREEN) |"),
                (29, "| ← +1 || se… (FULLSCREEN) |"),
                // The active tab wins.
                (28, " zeus | se… (FULLSCREEN) |"),
                (21, "| se… (FULLSCREEN) |"),
                // The tile is cut from its end.
                (12, "| se… (FULL"),
            ]
            .as_slice(),
        ),
        (
            "mouse1",
            false,
            4,
            &[
                (49, " zeus (mouse1) | ← +1 || server (SYNC) || +2 → |"),
                (46, " zeus (mouse1) | ← +1 || se… (SYNC) || +2 → |"),
                (45, " zeus (mouse1) | ← +1 || server (SYNC) |"),
                (44, " zeus (mouse1) | ← +1 || server (SYNC) |"),
                (38, " zeus (mouse1) | ← +1 || se… (SYNC) |"),
                (36, " zeus | ← +1 || server (SYNC) |"),
                (23, "| ← +1 || se… (SYNC) |"),
                (22, " zeus | se… (SYNC) |"),
            ],
        ),
        (
            "payments-api-refacto2",
            true,
            4,
            &[
                (
                    66,
                    " zeus (payments-api-refacto2) | ← +1 || server (FULLSCREEN) |",
                ),
                (
                    59,
                    " zeus (payments-api-refacto2) | ← +1 || se… (FULLSCREEN) |",
                ),
                (
                    58,
                    " zeus | editor || server (FULLSCREEN) || logs || tests |",
                ),
            ],
        ),
        // Without other tabs, only the session name gives way.
        (
            "mouse1",
            true,
            1,
            &[
                (36, " zeus (mouse1) | se… (FULLSCREEN) |"),
                (35, " zeus | server (FULLSCREEN) || + |"),
            ],
        ),
    ] {
        info.session_name = Some(SessionName::from(session));
        tabs[1].is_fullscreen_active = fullscreen;
        tabs[1].is_sync_panes_active = !fullscreen;
        let shown = if count == 1 { &tabs[1..2] } else { &tabs[..] };
        info.capabilities.arrow_fonts = false;
        bar.mode(&info);
        bar.tabs(shown);
        for (columns, row) in expected {
            let drawn = bar.render(1, *columns).remove(0);
            assert_eq!(drawn.replace(ARROW, "|"), *row, "{columns}");
        }
        for arrow_fonts in [false, true] {
            info.capabilities.arrow_fonts = arrow_fonts;
            bar.mode(&info);
            let arrow = usize::from(!arrow_fonts);
            // An arrow, a space, the shortest name and the free last column.
            for columns in arrow + 5..=100 {
                let row = bar.render(1, columns).remove(0);
                let named = row.contains(" se…") || row.contains(" ser");
                assert!(named, "{columns}: {row}");
            }
        }
    }
}

/// A short row gives up the session name, then most of the active name, then the host name, then the
/// overflow marker, and is cut last. The group row does the same for its active group.
#[test]
fn tab_bar_gives_up_space_in_order_and_keeps_targets_inside_the_row() {
    let mut bar = Bar::on("zeus");
    let name = "deploy-staging";
    let mut info = mode(true);
    info.session_name = Some(SessionName::from("payments-api-refactor"));
    info.session_ancestry = vec![SessionName::from("parent")];
    let session = " zeus (payments-api-refactor)  deploy-…  +1 → ";
    for (groups, nested, expected) in [
        (
            1,
            false,
            [(47, session), (46, " zeus  deploy-staging  other  + ")],
        ),
        (
            2,
            false,
            [(47, session), (46, " zeus  deploy-staging  other  + ")],
        ),
        (
            1,
            true,
            [
                (
                    56,
                    " zeus (parent ▸ payments-api-refactor)  deploy-…  +1 → ",
                ),
                (55, " zeus  deploy-staging  other  + "),
            ],
        ),
    ] {
        info.host_fullscreen = Some(nested);
        bar.mode(&info);
        bar.tabs(&[
            grouped(tab(0, name, true), 0, name),
            grouped(tab(1, "other", false), groups - 1, "other"),
        ]);
        let narrow = [
            (22, " zeus  deploy…  +1 → "),
            (18, " zeus  de…  +1 → "),
            (17, " ze…  de…  +1 → "),
            // Nothing of the host name is left to read.
            (14, " depl…  +1 → "),
            (12, " de…  +1 → "),
            // The marker no longer fits beside the shortest active name.
            (11, " ze…  de… "),
            (10, " z…  de… "),
            (9, " deplo… "),
            (6, " de… "),
            (5, " de…"),
            (3, " d"),
            (2, " "),
            (1, ""),
        ];
        for (columns, row) in expected.into_iter().chain(narrow) {
            let frame = bar.render(2, columns);
            assert_eq!(frame.len(), groups as usize);
            assert_eq!(frame[0], row, "{groups} groups, {columns} columns");
            let breadcrumb = nested && row.contains("parent");
            assert_eq!(bar.drawn(Target::HostSession), breadcrumb);
        }
        assert_eq!(bar.render(2, 9).pop().unwrap(), " deplo… ");
        for columns in 1..=80 {
            for (index, row) in bar.render(2, columns).iter().enumerate() {
                let regions = bar.regions().iter();
                let end = regions
                    .filter(|region| region.row == index)
                    .map(|region| region.columns.end)
                    .max();
                assert!(end.unwrap() <= row.chars().count() && row.chars().count() < columns);
            }
        }
    }
    // Flags leave part of the name, and the clients go first when the tile itself is cut.
    let mut flagged = tab(0, name, true);
    flagged.has_bell_notification = true;
    flagged.other_focused_clients = [1, 2].map(ClientId::new).into();
    bar.tabs(std::slice::from_ref(&flagged));
    for (columns, row) in [
        (21, " zeus  dep… [!] [  ]"),
        (20, " zeus  de… [!] [  ]"),
        (19, " ze…  de… [!] [  ]"),
        (12, " de… [!] [ "),
        (9, " de… [!]"),
    ] {
        assert_eq!(bar.render(1, columns)[0], row, "{columns}");
    }
    // The arrows and wide characters are cut whole.
    bar.mode(&mode(false));
    bar.tabs(&[tab(0, "界界界", true)]);
    for (columns, row) in [
        (8, format!("{ARROW} 界 … {ARROW}")),
        (7, format!("{ARROW} 界 … ")),
        (5, format!("{ARROW} 界 ")),
        (4, format!("{ARROW} ")),
        (2, ARROW.to_string()),
    ] {
        assert_eq!(bar.render(1, columns)[0], row, "{columns}");
    }
}

#[test]
fn tab_bar_displays_names_up_to_45_columns() {
    let mut bar = Bar::new();
    let name = "a".repeat(45);
    bar.tabs(&[tab(0, &name, true)]);
    let frame = bar.render(1, 200).remove(0);
    assert!(frame.contains(&name) && !frame.contains('…'), "{frame}");
    bar.tabs(&[tab(0, &"a".repeat(46), true)]);
    let frame = bar.render(1, 200).remove(0);
    assert!(frame.contains(&format!(" {}… ", "a".repeat(44))), "{frame}");
    assert_eq!(ellipsize("e\u{301}界x", 3), "e\u{301}…");
    assert_eq!(ellipsize("界界", 0), "");
}

#[test]
fn tab_bar_fits_the_active_tab_with_unicode_flags_and_collapsed_neighbors() {
    let mut bar = Bar::new();
    let mut tabs: Vec<_> = (0..12)
        .map(|i| tab(i, &format!("long-tab-{i}-界界界界界界界界界"), i == 6))
        .collect();
    tabs[6].is_fullscreen_active = true;
    tabs[6].has_bell_notification = true;
    tabs[6].other_focused_clients = [1, 10, 11].map(ClientId::new).into();
    assert!(bar.tabs(&tabs));
    assert!(!bar.tabs(&tabs));
    // An update without an active tab keeps the last valid one.
    assert!(!bar.tabs(&[]));
    assert!(!bar.tabs(&[tab(0, "gone", false)]));
    let frame = bar.render(1, 100).remove(0);
    for text in ["(FULLSCREEN) [!]", "…", "← +", " → "] {
        assert!(frame.contains(text), "{text}: {frame}");
    }
    assert!(bar.drawn(Target::Tab(6)));
    // The markers stand for the nearest hidden tabs.
    let (row, columns) = bar.at(Target::Tab(7));
    assert!(frame.contains("+5 → "), "{frame}");
    bar.click((row, columns.start), switch(8));
    bar.click((row, columns.end - 1), switch(8));
    for columns in [0, 1, 8, 20, 200] {
        bar.render(1, columns);
    }
    tabs[6].is_fullscreen_active = false;
    tabs[6].is_sync_panes_active = true;
    bar.tabs(&tabs);
    assert!(bar.render(1, 100)[0].contains("(SYNC) [!]"));
}

#[test]
fn tab_bar_colors_other_clients_by_their_slot_or_by_id_from_an_older_host() {
    let mut bar = Bar::new();
    let mut mode = ModeInfo::default();
    let users = &mut mode.style.colors.multiplayer_user_colors;
    users.player_3 = PaletteColor::Rgb((3, 3, 3));
    users.player_10 = PaletteColor::Rgb((10, 10, 10));
    bar.mode(&mode);
    let cursors = |bar: &mut Bar| {
        let frame = bar.cells(1, 80).remove(0);
        [3, 10].map(|n| {
            let color = format!("48;2;{n};{n};{n}");
            frame.iter().any(|(_, style)| style.contains(&color))
        })
    };
    let mut focused = tab(0, "main", true);
    focused.other_focused_clients = [40, 41, 42].map(ClientId::new).into();
    focused.other_focused_client_slots = vec![ColorSlot::new(3), None, ColorSlot::new(10)];
    bar.tabs(std::slice::from_ref(&focused));
    assert_eq!(cursors(&mut bar), [true, true]);
    // An older host's ID is the slot.
    focused.other_focused_clients = [3, 40].map(ClientId::new).into();
    focused.other_focused_client_slots = vec![];
    bar.tabs(&[focused]);
    assert_eq!(cursors(&mut bar), [true, false]);
}

#[test]
fn tab_bar_keeps_the_same_swap_keys_as_the_full_keymap() {
    let bind = |key: &str, actions| (key.parse::<KeyWithModifier>().unwrap(), actions);
    let unrelated = vec![bind("Alt x", vec![Action::Quit])];
    let keys = vec![
        (InputMode::Locked, unrelated.clone()),
        (
            InputMode::Normal,
            vec![
                bind("Alt a", vec![Action::NextSwapLayout]),
                bind("Alt b", vec![Action::PreviousSwapLayout, Action::Quit]),
                bind("Alt c", vec![Action::NextSwapLayout]),
                bind("Alt d", vec![]),
                bind("Alt e", vec![Action::PreviousSwapLayout]),
            ],
        ),
        (InputMode::Tmux, swap_keybinds().pop().unwrap().1),
    ];
    let mut full = Bar::new();
    let mut cached = Bar::new();
    let mut active = tab(0, "main", true);
    active.active_swap_layout_name = Some("stacked".into());
    for bar in [&mut full, &mut cached] {
        bar.tabs(std::slice::from_ref(&active));
    }
    cached.event(Event::InitialKeybinds(keys.clone()));
    for mode in [InputMode::Normal, InputMode::Tmux, InputMode::Locked] {
        let info = ModeInfo {
            mode,
            base_mode: Some(InputMode::Tmux),
            tab_groups: Some(false),
            ..Default::default()
        };
        cached.mode(&info);
        full.mode(&ModeInfo {
            keybinds: keys.clone(),
            ..info
        });
        assert_eq!(
            cached.0.plugin().swap_keys(mode),
            full.0.plugin().swap_keys(mode)
        );
        assert_eq!(cached.render(1, 120), full.render(1, 120));
    }
    assert_eq!(cached.0.plugin().mode.keybinds[1].1.len(), 3);
    // A nonempty keymap without swap bindings replaces the displayed keys immediately.
    cached.event(Event::InitialKeybinds(vec![(InputMode::Normal, unrelated)]));
    assert!(cached.0.plugin().swap_keys(InputMode::Normal).is_empty());
    assert!(cached.0.plugin().swap_keys(InputMode::Tmux).is_empty());
}

#[test]
fn tab_bar_reuses_keys_until_explicitly_cleared() {
    let mut bar = Bar::new();
    bar.tabs(&[tab(0, "main", true)]);
    bar.event(Event::InitialKeybinds(swap_keybinds()));
    let keys = bar.0.plugin().mode.keybinds.as_ptr();
    assert!(!bar.mode(&ModeInfo::default()));
    assert_eq!(bar.0.plugin().mode.keybinds.as_ptr(), keys);
    bar.event(Event::InitialKeybinds(vec![]));
    assert_eq!(bar.0.plugin().mode.keybinds, swap_keybinds());
    assert!(bar.mode(&ModeInfo::default()));
    assert!(bar.0.plugin().mode.keybinds.is_empty());
}

#[test]
fn tab_bar_swap_and_scroll_indicators_keep_cached_keys_and_dimmed_state() {
    let mut bar = Bar::new();
    let mut active = tab(0, "main", true);
    active.active_swap_layout_name = Some("stacked".into());
    bar.tabs(std::slice::from_ref(&active));
    bar.event(Event::InitialKeybinds(swap_keybinds()));
    // A mode update without a keymap keeps the one the bar has.
    bar.mode(&ModeInfo::default());
    let frame = bar.render(1, 100).remove(0);
    assert!(
        frame.contains("Alt <[]>") && frame.contains("STACKED"),
        "{frame}"
    );
    bar.mode(&ModeInfo {
        session_dimmed: Some(true),
        ..Default::default()
    });
    let cells = bar.cells(1, 100).remove(0);
    let (_, style) = cells
        .iter()
        .find(|(character, _)| *character == 'm')
        .unwrap();
    assert!(style.starts_with("3;"), "{style}");
    active.active_swap_layout_name = None;
    bar.tabs(std::slice::from_ref(&active));
    bar.event(Event::ActivePaneScroll(Some((2, 20))));
    assert!(bar.render(1, 100)[0].contains("[ SCROLL 2/20 ]"));
    // The default layout does not hide the position, even at the top.
    active.active_swap_layout_name = Some("BASE".into());
    bar.tabs(&[active]);
    bar.event(Event::ActivePaneScroll(Some((0, 20))));
    assert!(bar.render(1, 100)[0].contains("[ SCROLL 0/20 ]"));
    bar.event(Event::ActivePaneScroll(None));
    let frame = bar.render(1, 100).remove(0);
    assert!(
        !frame.contains("SCROLL") && frame.contains("BASE"),
        "{frame}"
    );
}

#[test]
fn tab_bar_single_group_keeps_session_and_alt_hints_on_the_tab_row() {
    let mut bar = Bar::new();
    bar.mode(&nested(mode(false)));
    bar.event(Event::InitialKeybinds(swap_keybinds()));
    let mut active = tab(0, "main", true);
    active.active_swap_layout_name = Some("stacked".into());
    let other = grouped(tab(1, "hidden", false), 1, "Other");
    for multiple in [false, true, false] {
        let mut tabs = vec![active.clone()];
        if multiple {
            tabs.push(other.clone());
        }
        bar.tabs(&tabs);
        let frame = bar.render(2, 120);
        assert_eq!(frame.len(), 1 + usize::from(multiple), "{frame:?}");
        for text in ["host", "(parent ▸ child) ", "Alt <[]>", "STACKED"] {
            assert!(frame[0].contains(text), "{text}: {frame:?}");
        }
        assert_eq!(frame[0].contains("Default"), multiple);
        assert_eq!(bar.drawn(Target::NewGroup), multiple);
        if multiple {
            assert!(frame[1].contains("main") && !frame[1].contains("host"));
            assert!(bar.hover(bar.start(Target::NewGroup)));
        } else {
            assert!(frame[0].contains("main"));
            assert_eq!(bar.0.plugin().hovered, None);
            bar.click(
                bar.start(Target::HostSession),
                PluginCommand::FocusHostSession,
            );
        }
    }
}

#[test]
fn tab_bar_group_row_filters_tabs_and_mouse_targets_keep_global_addresses() {
    let mut bar = Bar::new();
    bar.mode(&mode(false));
    bar.tabs(&[
        grouped(tab(0, "hidden", false), 0, "Default"),
        grouped(tab(1, "first", true), 4, "工程"),
        grouped(tab(2, "second", false), 4, "工程"),
    ]);
    let frame = bar.render(2, 120);
    assert!(
        frame[0].contains("Default") && frame[0].contains("工 程 "),
        "{frame:?}"
    );
    assert!(
        frame[1].contains("first") && frame[1].contains("second"),
        "{frame:?}"
    );
    assert!(!frame.concat().contains("hidden"));
    let second = bar.start(Target::Tab(1));
    bar.click(second, switch(3));
    bar.hover(second);
    assert_eq!(bar.0.plugin().hovered, Some(Target::Tab(1)));
    let group = bar.start(Target::Group(0));
    bar.hover(group);
    assert_eq!(bar.0.plugin().hovered, Some(Target::Group(0)));
    bar.click(group, run(Action::SwitchTabGroup { id: 0 }));
    bar.sends(Mouse::ScrollUp(1), switch(3));
    let single = bar.render(1, 120);
    assert_eq!(single.len(), 1);
    assert!(single[0].contains("first") && !single[0].contains("Default"));
    for columns in [1, 2, 8, 20] {
        bar.render(2, columns);
    }
}

#[test]
fn tab_bar_group_plus_matches_tab_plus_styling_with_hover_arrows_and_dimming() {
    let mut bar = Bar::new();
    bar.tabs(&[
        tab(0, "main", true),
        tab(1, "second", false),
        grouped(tab(2, "other", false), 1, "Other"),
    ]);
    let button = |bar: &mut Bar, target| {
        let frame = bar.cells(2, 80);
        let (row, columns) = bar.at(target);
        frame[row][columns].to_vec()
    };
    for (arrow_fonts, dimmed) in [(false, false), (false, true), (true, false), (true, true)] {
        bar.mode(&ModeInfo {
            session_dimmed: Some(dimmed),
            ..mode(arrow_fonts)
        });
        let plain = button(&mut bar, Target::NewGroup);
        assert_eq!(plain, button(&mut bar, Target::NewTab));
        bar.hover(bar.start(Target::NewGroup));
        let hovered = button(&mut bar, Target::NewGroup);
        assert_eq!(plain == hovered, arrow_fonts || dimmed);
        bar.hover(bar.start(Target::NewTab));
        assert_eq!(plain, button(&mut bar, Target::NewGroup));
        assert_eq!(hovered, button(&mut bar, Target::NewTab));
        bar.hover((1, 79));
    }
}

#[test]
fn tab_bar_group_items_match_tab_hover_with_arrows_and_dimming() {
    let mut bar = Bar::new();
    // Skip the flat first edge while preserving alternating tile colors.
    let tabs: Vec<_> = ["first", "second", "inactive", "selected", "hidden"]
        .into_iter()
        .enumerate()
        .map(|(index, name)| {
            let tab = tab(index, name, index == 3);
            if index == 4 {
                grouped(tab, 0, "inactive")
            } else {
                grouped(tab, 1, "selected")
            }
        })
        .collect();
    bar.tabs(&tabs);
    let item = |bar: &mut Bar, target| {
        let frame = bar.cells(2, 120);
        let (row, columns) = bar.at(target);
        frame[row][columns].to_vec()
    };
    for (arrow_fonts, dimmed) in [(false, false), (false, true), (true, false), (true, true)] {
        bar.mode(&ModeInfo {
            session_dimmed: Some(dimmed),
            ..mode(arrow_fonts)
        });
        for index in [0, 1] {
            let (group, tab) = (Target::Group(index), Target::Tab(index + 2));
            let plain = item(&mut bar, group);
            assert_eq!(plain, item(&mut bar, tab));
            bar.hover(bar.start(group));
            let hovered = item(&mut bar, group);
            assert_eq!(plain == hovered, index == 1 || arrow_fonts || dimmed);
            bar.hover(bar.start(tab));
            assert_eq!(plain, item(&mut bar, group));
            assert_eq!(hovered, item(&mut bar, tab));
            bar.hover((0, 119));
            assert_eq!(plain, item(&mut bar, tab));
        }
    }
}

#[test]
fn tab_bar_discards_stale_hits_before_a_batched_repaint() {
    let mut bar = Bar::new();
    let mut tabs = [
        tab(0, "A", true),
        grouped(tab(1, "B", false), 2, "Other"),
        tab(2, "C", false),
    ];
    bar.tabs(&tabs);
    bar.render(1, 100);
    let c = bar.start(Target::Tab(1));
    bar.mode(&ModeInfo {
        tab_groups: Some(false),
        ..Default::default()
    });
    bar.click_does_nothing(c);
    bar.sends(Mouse::ScrollUp(1), switch(2));
    bar.render(1, 100);
    bar.click(bar.start(Target::Tab(2)), switch(3));

    bar.mode(&ModeInfo::default());
    bar.render(2, 100);
    let other = bar.start(Target::Group(1));
    tabs[1] = grouped(tab(1, "B", false), 3, "Replacement");
    bar.tabs(&tabs);
    bar.click_does_nothing(other);
    bar.render(2, 100);
    bar.click(
        bar.start(Target::Group(1)),
        run(Action::SwitchTabGroup { id: 3 }),
    );
}

#[test]
fn tab_bar_discards_stale_hits_when_inactive_tabs_swap_or_reuse_an_id() {
    for (filtered, has_incarnation) in [(false, true), (true, true), (false, false)] {
        let mut bar = Bar::new();
        bar.mode(&mode(false));
        let mut tabs = vec![tab(0, "A", true)];
        if filtered {
            tabs.push(grouped(tab(1, "D", false), 2, "Other"));
        }
        let b = tabs.len();
        let c = b + 1;
        tabs.extend([tab(b, "B", false), tab(c, "C", false)]);
        for (id, tab) in tabs.iter_mut().enumerate() {
            tab.tab_id = TabId::new(id);
            tab.incarnation = has_incarnation.then(|| tab.name.clone());
        }
        bar.tabs(&tabs);
        bar.render(1, 100);
        let old_b = bar.start(Target::Tab(1));
        assert!(bar.hover(old_b));

        tabs.swap(b, c);
        tabs[b].position = TabPosition::new(b);
        tabs[c].position = TabPosition::new(c);
        assert!(bar.tabs(&tabs));
        bar.click_does_nothing(old_b);
        assert_eq!(bar.0.plugin().hovered, None);
        let second = if filtered { 3 } else { 2 };
        bar.sends(Mouse::ScrollUp(1), switch(second));

        bar.render(1, 100);
        let new_b = bar.start(Target::Tab(2));
        bar.click(new_b, switch(second + 1));
        tabs[c].incarnation = Some("replacement".into());
        assert!(bar.tabs(&tabs));
        bar.click_does_nothing(new_b);
    }
}

#[test]
fn tab_bar_disabled_groups_show_all_tabs_and_move_chrome_on_live_mode_updates() {
    let mut bar = Bar::new();
    let mut current = grouped(tab(1, "current", true), 1, "group-1");
    current.active_swap_layout_name = Some("vertical".into());
    bar.tabs(&[grouped(tab(0, "other", false), 0, "group-0"), current]);
    let mut mode = ModeInfo {
        session_name: Some(SessionName::from("session")),
        tab_groups: Some(true),
        ..Default::default()
    };
    bar.mode(&mode);
    assert!(!bar.render(2, 180).concat().contains("other"));
    mode.tab_groups = Some(false);
    assert!(bar.mode(&mode));
    let frame = bar.render(2, 180);
    assert_eq!(frame.len(), 1);
    for label in ["host", "(session)", "other", "current", "VERTICAL"] {
        assert!(frame[0].contains(label), "missing {label}: {frame:?}");
    }
    assert!(!frame[0].contains("group-"));
    assert!(!bar.drawn(Target::NewGroup));
    bar.click(bar.start(Target::Tab(0)), switch(1));
    for columns in [1, 2, 8, 20] {
        bar.render(1, columns);
    }
    mode.tab_groups = Some(true);
    bar.mode(&mode);
    let frame = bar.render(2, 180);
    assert!(frame[0].contains("group-0") && frame[0].contains("group-1"));
    assert!(!frame.concat().contains("other"));
}

#[test]
fn tab_bar_project_row_owns_session_details_indicators_and_breadcrumb_clicks() {
    let mut bar = Bar::new();
    bar.mode(&nested(mode(false)));
    let other = grouped(tab(1, "main", false), 1, "Other");
    let project = grouped(tab(0, "main", true), 0, "Project");
    bar.tabs(&[project.clone(), other]);
    bar.hint(4, "HINT");
    let frame = bar.render(2, 100);
    for text in ["host", "parent ▸ child", "Project"] {
        assert!(frame[0].contains(text), "{text}: {frame:?}");
    }
    // The status ends one column before the edge.
    assert!(frame[0].ends_with("HINT") && width(&frame[0]) == 99);
    assert!(frame[1].contains("main") && frame[1].contains('+'));
    assert!(!frame[1].contains("host") && !frame[1].contains("HINT"));
    bar.click((0, 7), PluginCommand::FocusHostSession);
    bar.click_does_nothing((1, 7));
    bar.click(
        bar.start(Target::Group(1)),
        run(Action::SwitchTabGroup { id: 1 }),
    );
    bar.event(Event::InputReceived);
    bar.event(Event::ActivePaneScroll(Some((3, 10))));
    let frame = bar.render(2, 100);
    assert!(frame[0].contains("[ SCROLL 3/10 ]") && !frame[1].contains("SCROLL"));
    let mut alone = project;
    alone.active_swap_layout_name = Some("stack".into());
    bar.tabs(&[alone]);
    for columns in [1, 10, 25, 40] {
        bar.render(2, columns);
    }
    let frame = bar.render(2, 100);
    assert_eq!(frame.len(), 1);
    for text in ["host", "main", "STACK"] {
        assert!(frame[0].contains(text), "{text}: {frame:?}");
    }
}

#[test]
fn tab_bar_project_overflow_clicks_account_for_the_host_prefix() {
    let mut bar = Bar::new();
    let tabs: Vec<_> = (0..6)
        .map(|id| grouped(tab(id, "main", id == 5), id as u32, &format!("Project{id}")))
        .collect();
    bar.tabs(&tabs);
    let frame = bar.render(2, 30).remove(0);
    for text in ["host", "Project5", "+5"] {
        assert!(frame.contains(text), "{text}: {frame}");
    }
    let marker = frame
        .chars()
        .position(|character| character == '+')
        .unwrap();
    bar.click((0, marker), run(Action::SwitchTabGroup { id: 4 }));
    bar.click((0, 1), run(Action::OpenSessions));
}

#[test]
fn tab_bar_group_and_tab_plus_buttons_have_separate_actions_and_hover_state() {
    let mut bar = Bar::new();
    bar.mode(&mode(false));
    bar.tabs(&[
        grouped(tab(0, "main", true), 0, "Default"),
        grouped(tab(1, "main", false), 1, "Other"),
    ]);
    let rows = bar.cells(2, 80);
    let group_button = bar.start(Target::NewGroup);
    let tab_button = bar.start(Target::NewTab);
    for (at, changed) in [
        (group_button, true),
        (group_button, false),
        (tab_button, true),
        (tab_button, false),
        (group_button, true),
        ((1, 79), true),
        ((1, 79), false),
    ] {
        assert_eq!(bar.hover(at), changed, "{at:?}");
    }
    // The focused group has nothing to highlight.
    bar.hover(bar.start(Target::Group(0)));
    assert_eq!(bar.cells(2, 80), rows);
    let other = bar.start(Target::Group(1));
    for at in [other, group_button, other] {
        assert!(bar.hover(at));
    }
    bar.click(group_button, run(Action::NewTabGroup));
    bar.click(tab_button, NEW_TAB);
    assert!(bar.hover(group_button));
    // Without the group row, its button is neither hovered nor clickable.
    bar.render(1, 80);
    assert!(!bar.hover((0, 79)));
    assert!(!bar.drawn(Target::NewGroup));
    bar.render(2, 80);
    assert!(bar.hover(group_button));
}

#[test]
fn tab_bar_group_plus_hit_range_follows_width_status_and_arrow_font_changes() {
    let mut bar = Bar::new();
    for arrow_fonts in [false, true] {
        bar.mode(&mode(arrow_fonts));
        bar.tabs(&[
            grouped(tab(0, "main", true), 0, "Default"),
            grouped(tab(1, "main", false), 1, "Other"),
        ]);
        let wide = bar.render(2, 80).remove(0);
        let button = (
            0,
            wide.chars().position(|character| character == '+').unwrap(),
        );
        bar.hover(button);
        assert!(!bar.hover(button));
        for columns in [1, 10, 16] {
            let row = bar.render(2, columns).remove(0);
            assert!(!bar.drawn(Target::NewGroup), "{row}");
            bar.click_does_nothing(button);
        }
        // The other group keeps its tile or a marker, so this is the widest hint that fits.
        let widest = if arrow_fonts { 58 } else { 54 };
        bar.hint(widest, &"h".repeat(widest));
        let row = bar.render(2, 80).remove(0);
        assert!(row.contains("hhh") && row.contains("+1 →"), "{row}");
        assert!(!bar.drawn(Target::NewGroup), "{row}");
        bar.click_does_nothing(button);
        bar.hint(widest + 1, &"h".repeat(widest + 1));
        assert_eq!(bar.render(2, 80)[0], wide);
        bar.event(Event::InputReceived);
        assert_eq!(bar.render(2, 80)[0], wide);
        bar.click(button, run(Action::NewTabGroup));
    }
}

#[test]
fn tab_bar_strips_control_characters_and_survives_refused_commands() {
    let mut bar = Bar::new();
    let mut active = grouped(tab(0, "ma\x1b[31m\rin", true), 0, "De\nfault");
    active.active_swap_layout_name = Some("sta\x07ck".into());
    bar.mode(&ModeInfo {
        session_name: Some(SessionName::from("sess\x1b]0;x\x07ion")),
        ..mode(true)
    });
    bar.tabs(&[active, grouped(tab(1, "other", false), 1, "Other")]);
    let Ok(Value::Frame(frame)) = bar.0.render(CLIENT, 2, 120).unwrap().value else {
        panic!("missing frame")
    };
    assert!(!frame.contains("\x1b[31m") && !frame.contains("\x1b]") && !frame.contains('\x07'));
    assert_eq!(frame.matches(['\r', '\n']).count(), 2, "{frame:?}");
    let button = bar.start(Target::NewTab);
    let command = serde_json::json!({"NewTab": {"name": null, "cwd": null}});
    bar.0.expect_raw(command, Err("refused".into()));
    bar.event(Event::Mouse(Mouse::LeftClick(button.0 as isize, button.1)));
}

#[test]
fn cutout_moves_breadcrumb_markers_and_controls_with_their_targets() {
    let mut bar = Bar::new();
    let mut tabs: Vec<_> = (0..6)
        .map(|id| grouped(tab(id, "main", id == 5), id as u32, &format!("Project{id}")))
        .collect();
    tabs.push(grouped(tab(6, "other", false), 5, "Project5"));
    bar.tabs(&tabs);
    let mut info = nested(mode(false));
    info.top_cutout = cutout(8, 22).top_cutout;
    bar.mode(&info);
    bar.event(Event::ActivePaneScroll(Some((2, 20))));
    let rows = bar.render(2, 180);
    assert!(rows[0].contains("[ SCROLL 2/20 ]"));
    assert_eq!(bar.start(Target::HostSession), (0, 22));
    bar.click((0, 22), PluginCommand::FocusHostSession);
    bar.click(bar.start(Target::Tab(1)), switch(7));
    let (_, plus) = bar.at(Target::NewGroup);
    assert!(bar.hover((0, plus.end - 1)));
    assert!(bar.hover((0, plus.end)));
    bar.click_does_nothing((0, plus.end));
    bar.event(Event::ActivePaneScroll(None));
    info.top_cutout = cutout(6, 16).top_cutout;
    bar.mode(&info);
    let row = &bar.render(2, 40)[0];
    assert!(row.contains("+5"), "{row}");
    let (_, marker) = bar.at(Target::Group(4));
    assert_eq!(marker.start, 16);
    assert!(bar.hover((0, marker.start)));
    assert!(bar.hover((0, 15)));
    bar.click_does_nothing((0, 15));
    bar.click((0, marker.end - 1), run(Action::SwitchTabGroup { id: 4 }));
    tabs[5].active_swap_layout_name = Some("vertical".into());
    bar.tabs(&tabs);
    assert!(bar.render(2, 180)[0].contains("VERTICAL"));
}

// Complete SDK frames captured at 5fb379467, before cutout layout and host newline conversion.
#[test]
fn plain_swap_frame_bytes() {
    let fill = "\x1b[48;5;238m\x1b[0K";
    let edge = "\x1b[38;5;238;48;5;238m\x1b[0m";
    let host = "\x1b[1;38;5;245;48;5;238m host \x1b[0m";
    let pad = "\x1b[38;5;238;48;5;238m";
    let plus = format!("{edge}\x1b[1;38;5;16;48;5;238m + \x1b[0m{edge}");
    let faded = |c| format!("{edge}\x1b[3;38;5;16;48;5;238m {c} \x1b[0m{edge}");
    let selected = format!(
        "{host}\x1b[38;5;238;48;5;154m\x1b[0m\x1b[1;38;5;16;48;5;154m A \x1b[0m\
         \x1b[38;5;154;48;5;238m\x1b[0m{fill}{plus}{pad}{:75}\x1b[0m\
         \x1bPyribbon;x66,65,83,69\x1b\\{fill}",
        ""
    );
    let dirty = format!(
        "{host}\x1b[1;38;5;16;48;5;154m A \x1b[0m{fill}\x1b[1;38;5;16;48;5;255m + \x1b[0m\
         {pad}{:71}\x1b[0m\x1bPytext;z0,1,2,3,6,7$32,65,108,116,32,60,91,93,62,32\x1b\\\
         \x1bPyribbon;66,65,83,69\x1b\\{fill}",
        ""
    );
    let dimmed = format!(
        "\x1b[2;48;5;238m host \x1b[0m{}{}{fill}{}{pad}{:60}\x1b[0m\
         \x1bPytext;zd32,65,108,116,32,60,91,93,62,32\x1b\\\x1bPyribbon;d66,65,83,69\x1b\\\
         {fill}\r\n{}{fill}{}{fill}",
        faded('G'),
        faded('H'),
        faded('+'),
        "",
        faded('A'),
        faded('+')
    );
    for (rows, no_arrows, dirty, dim, keys, expected) in [
        (1, false, false, false, false, selected),
        (1, true, true, false, true, dirty),
        (2, false, false, true, true, dimmed),
    ] {
        let mut bar = Bar::new();
        let mut active = grouped(tab(0, "A", true), 0, "G");
        active.active_swap_layout_name = Some("base".into());
        active.is_swap_layout_dirty = dirty;
        bar.tabs(&[active, grouped(tab(1, "B", false), 1, "H")]);
        let mut m = mode(no_arrows);
        m.session_dimmed = Some(dim);
        if keys {
            m.keybinds = swap_keybinds();
        }
        bar.mode(&m);
        assert_eq!(unmarked(&bar.raw(rows, 100)), expected);
        m.top_cutout = Some(CutoutColumns {
            start: 99,
            end: 110,
            rows: 1,
        });
        bar.mode(&m);
        assert_eq!(unmarked(&bar.raw(rows, 100)), expected);
        m.top_cutout = Some(CutoutColumns {
            start: 30,
            end: 50,
            rows: 1,
        });
        bar.mode(&m);
        assert!(bar.raw(rows, 100).contains("\x1bPyribbon;"));
        m.top_cutout = None;
        bar.mode(&m);
        assert_eq!(unmarked(&bar.raw(rows, 100)), expected);
    }
}

#[test]
fn tabs_are_marked_as_buttons_without_their_right_arrows() {
    let mut bar = Bar::new();
    bar.mode(&mode(false));
    bar.tabs(&[
        grouped(tab(0, "one", false), 0, "G"),
        grouped(tab(1, "two", true), 0, "G"),
        grouped(tab(2, "other", false), 1, "H"),
    ]);
    let marked = |marks: &[(&'static str, &str)]| -> Vec<_> {
        marks
            .iter()
            .map(|(mark, face)| (*mark, format!("{}{face}", edge(&mode(false)))))
            .collect()
    };
    let frame = bar.raw(2, 60);
    let rows: Vec<_> = frame.split("\r\n").collect();
    assert_eq!(
        faces(rows[0]),
        marked(&[("2;0", " G "), ("1;0", " H "), ("1;0", " + ")])
    );
    assert_eq!(
        faces(rows[1]),
        marked(&[("1;0", " one "), ("2;0", " two "), ("1;0", " + ")])
    );

    // A dimmed session does not show which tab is active.
    let mut dimmed = mode(false);
    dimmed.session_dimmed = Some(true);
    bar.mode(&dimmed);
    assert!(!bar.raw(2, 60).contains("\x1b[=2"));

    // A cut tile is a face too, and still ends its mark.
    let mut bar = Bar::new();
    bar.mode(&mode(false));
    bar.tabs(&[tab(0, "a-long-name", true)]);
    for columns in 1..12 {
        let frame = bar.raw(1, columns);
        assert_eq!(
            frame.matches("\x1b[=2;0m").count() + frame.matches("\x1b[=1;0m").count(),
            frame.matches("\x1b[=0m").count(),
            "{columns}: {frame:?}"
        );
    }
}

#[test]
fn tall_tabs_beside_a_cutout_are_one_button() {
    let mut bar = Bar::new();
    bar.mode(&tall_cutout(30, 50, 3));
    bar.tabs(&[tab(0, "one", true), tab(1, "two", false)]);
    let frame = bar.raw(3, 80);
    let rows: Vec<_> = frame.split("\r\n").collect();
    assert_eq!(rows.len(), 3);
    for (index, row) in rows.iter().enumerate() {
        let marks: Vec<_> = faces(row).into_iter().map(|(mark, _)| mark).collect();
        let expected = if index == 0 {
            ["2;0", "1;0", "1;0"]
        } else {
            ["2;1", "1;1", "1;1"]
        };
        assert_eq!(marks, expected, "row {index}");
    }
}

#[test]
fn tab_bar_replay_cap_keeps_an_ordered_name_budget() {
    for cap in [0, 7, 8] {
        let mut bar = TabBar::with_name_cap(cap);
        bar.tabs_changed(viewer(&CLIENT), vec![tab(0, "123456789", true)]);
        assert!(bar
            .frame(&viewer(&CLIENT), false, 1, 100)
            .output
            .contains("1234567…"));
    }
}

#[test]
fn cutout_plus_hover_tracks_final_regions_after_expiry_and_resize() {
    for (rows, target, command) in [
        (1, Target::NewTab, NEW_TAB),
        (2, Target::NewGroup, run(Action::NewTabGroup)),
    ] {
        let mut bar = Bar::new();
        let mut m = mode(false);
        m.top_cutout = Some(CutoutColumns {
            start: 30,
            end: 50,
            rows: 1,
        });
        bar.mode(&m);
        bar.tabs(&[
            grouped(tab(0, "A", true), 0, "G"),
            grouped(tab(1, "B", false), 0, "G"),
            grouped(tab(2, "C", false), 1, "H"),
        ]);
        bar.hint(10, "0123456789");
        let plain = bar.cells(rows, 100)[0][81].clone();
        assert_eq!(bar.at(target), (0, 81..84));
        assert!(bar.hover((0, 81)));
        let highlighted = bar.cells(rows, 100)[0][81].clone();
        assert_ne!(plain, highlighted);
        assert_eq!(bar.cells(rows, 100)[0][81], highlighted);
        assert!(bar.timer());
        // The button stays where it is without the hint.
        assert_eq!(bar.cells(rows, 100)[0][81], highlighted);
        assert_eq!(bar.at(target), (0, 81..84));
        bar.click((0, 81), command);
        assert_eq!(bar.cells(rows, 90)[0][71], plain);
        assert_eq!(bar.at(target), (0, 71..74));
        assert!(bar.hover((0, 71)));
        bar.raw(rows, 3);
        assert!(!bar.drawn(target));
        assert_eq!(bar.0.plugin().hovered, None);
    }
}

#[test]
fn cutout_hover_survives_a_title_change_but_clears_when_a_group_moves() {
    let mut bar = Bar::new();
    let mut m = mode(false);
    m.top_cutout = Some(CutoutColumns {
        start: 30,
        end: 50,
        rows: 1,
    });
    bar.mode(&m);
    // A label's column and cell. The labels are centered in tabs of any width.
    let label = |bar: &mut Bar, rows, name| {
        let row = bar.cells(rows, 100).remove(0);
        let column = row.iter().position(|cell| cell.0 == name).unwrap();
        (column, row[column].clone())
    };
    let mut tabs = [tab(0, "A", true), tab(1, "B", false), tab(2, "C", false)];
    bar.tabs(&tabs);
    let (column, plain) = label(&mut bar, 1, 'C');
    assert!(bar.hover((0, column)));
    let highlighted = label(&mut bar, 1, 'C');
    assert_ne!(highlighted.1, plain);
    tabs[0].name = "Alpha".into();
    bar.tabs(&tabs);
    assert_eq!(label(&mut bar, 1, 'C'), highlighted);
    bar.click((0, column), switch(3));

    bar.tabs(&[
        grouped(tab(0, "A", false), 0, "G"),
        grouped(tab(1, "B", false), 1, "H"),
        grouped(tab(2, "C", true), 2, "I"),
    ]);
    let (column, plain) = label(&mut bar, 2, 'G');
    assert!(column < 30);
    assert!(bar.hover((0, column)));
    assert_ne!(label(&mut bar, 2, 'G').1, plain);
    m.top_cutout = Some(CutoutColumns {
        start: 3,
        end: 30,
        rows: 1,
    });
    bar.mode(&m);
    let (moved, cell) = label(&mut bar, 2, 'G');
    assert!(moved >= 30);
    assert_eq!(cell, plain);
    bar.click_does_nothing((0, column));
    bar.click((0, moved), run(Action::SwitchTabGroup { id: 0 }));
    bar.hover((0, moved));
    m.capabilities.arrow_fonts = true;
    bar.mode(&m);
    bar.raw(2, 100);
    assert_eq!(bar.0.plugin().hovered, None);
}

const OTHER: Actor = Actor {
    id: 2,
    generation: None,
};

/// Eight tabs, all of which fit in 100 columns while 30 hide the last ones.
fn eight_tabs() -> Vec<TabInfo> {
    (0..8)
        .map(|index| tab(index, &format!("tab{index}"), index == 0))
        .collect()
}

impl Bar {
    fn retire(&mut self, client: Actor) {
        let retire = Operation::RetireClient(Retire { client });
        self.0.call(None, retire).unwrap();
    }

    fn draw_for(&mut self, actor: Actor, columns: usize) -> String {
        let done = self.0.render(actor, 1, columns).unwrap();
        self.0.verify().unwrap();
        let Ok(Value::Frame(frame)) = done.value else {
            panic!("missing frame: {done:?}")
        };
        frame
    }
}

#[test]
fn tab_bar_keeps_a_hover_while_other_viewers_are_drawn() {
    // The other bar hides the tab, or is as wide. It is drawn before the hover or only after it.
    for columns in [30, 100] {
        for drawn_before in [false, true] {
            let mut bar = Bar::new();
            bar.mode(&mode(false));
            bar.tabs(&eight_tabs());
            let plain = bar.raw(1, 100);
            let target = Target::Tab(6);
            let at = bar.start(target);
            if drawn_before {
                bar.draw_for(OTHER, columns);
            }
            let other_plain = {
                let mut fresh = Bar::new();
                fresh.mode(&mode(false));
                fresh.tabs(&eight_tabs());
                fresh.draw_for(OTHER, columns)
            };
            assert!(bar.hover(at));
            let other = bar.draw_for(OTHER, columns);
            // The highlight is shared where the tab is shown at all.
            assert_eq!(other == other_plain, columns == 30);
            assert_eq!(bar.0.plugin().hovered, Some(target));
            let highlighted = bar.raw(1, 100);
            assert_ne!(highlighted, plain);
            bar.draw_for(OTHER, columns);
            assert_eq!(bar.raw(1, 100), highlighted);
        }
    }
}

#[test]
fn tab_bar_clears_a_hover_when_the_tile_moves_for_the_hovering_viewer() {
    let mut bar = Bar::new();
    bar.mode(&mode(false));
    bar.tabs(&eight_tabs());
    let plain = bar.raw(1, 100);
    bar.draw_for(OTHER, 100);
    let at = bar.start(Target::Tab(6));
    assert!(bar.hover(at));
    bar.draw_for(OTHER, 30);
    bar.raw(1, 100);
    assert_eq!(bar.0.plugin().hovered, Some(Target::Tab(6)));
    bar.raw(1, 30);
    assert_eq!(bar.0.plugin().hovered, None);
    assert_eq!(bar.raw(1, 100), plain);
}

#[test]
fn tab_bar_clicks_use_the_clicking_viewers_regions() {
    let mut bar = Bar::new();
    bar.mode(&mode(false));
    bar.tabs(&eight_tabs());
    let last = bar.raw(1, 100);
    assert!(!last.is_empty());
    let (row, column) = bar.start(Target::Tab(6));
    // The narrow bar is drawn last and ends before that column.
    bar.draw_for(OTHER, 30);
    let click = Event::Mouse(Mouse::LeftClick(row as isize, column));
    bar.0.update(OTHER, click.clone()).unwrap();
    bar.0.verify().unwrap();
    bar.click((row, column), switch(7));
    // The other viewer's own layout decides what its clicks reach.
    bar.draw_for(OTHER, 100);
    bar.raw(1, 30);
    bar.click_does_nothing((row, column));
    bar.0.expect(switch(7), TypedReply::Unit(())).unwrap();
    bar.0.update(OTHER, click).unwrap();
    bar.0.verify().unwrap();
}

#[test]
fn tab_bar_forgets_a_retired_viewer_and_its_hover() {
    let mut bar = Bar::new();
    bar.mode(&mode(false));
    bar.tabs(&eight_tabs());
    bar.raw(1, 100);
    bar.draw_for(OTHER, 100);
    let at = bar.start(Target::Tab(6));
    let hover = Event::Mouse(Mouse::Hover(at.0 as isize, at.1));
    // The hover of a viewer that stays is kept.
    assert!(bar.hover(at));
    bar.retire(OTHER);
    assert_eq!(bar.0.plugin().hovered, Some(Target::Tab(6)));
    assert!(!bar.0.plugin().regions.contains_key(&viewer(&OTHER)));
    assert!(bar.0.plugin().regions.contains_key(&viewer(&CLIENT)));
    bar.draw_for(OTHER, 100);
    bar.0.update(OTHER, hover).unwrap();
    bar.retire(OTHER);
    assert_eq!(bar.0.plugin().hovered, None);
}

/// The tiles in the first row on each side of a cutout, in order, without the controls.
fn sides_of(bar: &Bar, gap: &Range<usize>) -> [Vec<Region>; 2] {
    let tiles = bar.regions().iter().filter(|region| {
        region.row == 0 && matches!(region.target, Target::Tab(_) | Target::Group(_))
    });
    let (left, right) = tiles
        .cloned()
        .partition(|region| region.columns.end <= gap.start);
    [left, right]
}

#[test]
fn cutout_allocates_buttons_before_titles_and_selection() {
    let mut bar = Bar::new();
    let names = [
        "an unusually long first title that wraps",
        "界",
        "zsh",
        "👩‍💻 build",
        "e\u{301}",
    ];
    for height in 1..=3 {
        let mut info = tall_cutout(43, 60, height);
        info.session_name = None;
        bar.mode(&info);
        // 37 columns on each side, after the host and before the new-tab button and the status.
        for widths in [
            &[37][..],
            &[37, 37],
            &[19, 18, 37],
            &[19, 18, 19, 18],
            &[13, 12, 12, 19, 18],
        ] {
            let count = widths.len();
            for active in 0..count {
                let mut tabs: Vec<_> = names[..count]
                    .iter()
                    .enumerate()
                    .map(|(i, name)| tab(i, name, i == active))
                    .collect();
                tabs[active].is_fullscreen_active = true;
                tabs[active].has_bell_notification = true;
                tabs[active].other_focused_clients = vec![ClientId::new(2)];
                bar.tabs(&tabs);
                let rows = bar.cells(height, 116);
                for (line, row) in rows.iter().enumerate() {
                    // The status columns end only the middle row.
                    assert!(row.len() == 115 || (row.len() == 100 && line != (height - 1) / 2));
                    assert!(row[43..60].iter().all(|cell| cell.0 == ' '));
                    let mut start = 6;
                    for (i, width) in widths.iter().enumerate() {
                        if start == 43 {
                            start = 60;
                        }
                        assert!(bar.regions().contains(&Region {
                            row: line,
                            columns: start..start + width,
                            target: Target::Tab(i),
                        }));
                        start += width;
                    }
                }
                assert_eq!(bar.at(Target::NewTab).1, 97..100);
            }
        }
    }
}

#[test]
fn cutout_reserves_the_same_layout_space_across_focus_changes() {
    for (height, columns) in [(1, 88), (1, 98), (2, 98)] {
        let mut bar = Bar::new();
        bar.mode(&tall_cutout(36, 50, height));
        let mut tabs = eight_tabs();
        tabs.truncate(4);
        tabs[0].active_swap_layout_name = Some("base".into());
        tabs[1].active_swap_layout_name = Some("vertical".into());
        let mut original = None;
        for active in 0..3 {
            for (index, tab) in tabs.iter_mut().enumerate() {
                tab.active = index == active;
            }
            bar.tabs(&tabs);
            let rows = bar.render(height, columns);
            let text = rows.concat();
            assert_eq!(text.contains("BASE"), active == 0);
            assert_eq!(text.contains("VERTICAL"), active == 1);
            let regions = original.get_or_insert_with(|| bar.regions().to_vec());
            assert_eq!(bar.regions(), regions.as_slice(), "{rows:?}");
            if columns == 88 {
                assert!(text.contains("+1 →"));
                bar.click((0, 63), switch(4));
                bar.click((0, 70), NEW_TAB);
            } else {
                bar.click((0, 67), switch(4));
            }
        }
    }
}

#[test]
fn cutout_drops_a_layout_that_crowds_out_the_overflow_marker() {
    let mut bar = Bar::new();
    bar.mode(&cutout(36, 50));
    let mut tabs = named_tabs(&["aaaaaa", "bbbbbb", "cccccc", "dddddd"], "base");
    tabs[1].active_swap_layout_name = Some("vertical".into());
    tabs[3].active_swap_layout_name = Some("x".repeat(20));
    bar.tabs(&tabs);
    bar.render(1, 80);
    let expected = bar.regions().to_vec();
    tabs[0].active = false;
    tabs[1].active = true;
    bar.tabs(&tabs);
    bar.render(1, 80);
    assert_eq!(bar.regions(), expected);
    bar.click((0, 67), switch(4));
    bar.click((0, 76), NEW_TAB);
}

#[test]
fn cutout_keeps_tab_four_clickable_after_focus_and_scroll_updates() {
    let mut bar = Bar::new();
    bar.mode(&cutout(36, 50));
    let mut tabs = named_tabs(&["one", "two", "three", "four"], "vertical");
    tabs[1].active_swap_layout_name = Some("vertical".into());
    tabs[2].active_swap_layout_name = Some("base".into());
    bar.tabs(&tabs);
    bar.render(1, 99);
    let expected = bar.regions().to_vec();
    bar.click((0, 67), switch(4));
    tabs[0].active = false;
    tabs[1].active = true;
    bar.tabs(&tabs);
    bar.event(Event::ActivePaneScroll(Some((2, 20))));
    assert!(bar.render(1, 99)[0].contains("VERTICAL"));
    assert_eq!(bar.regions(), expected);
    bar.click((0, 67), switch(4));
    bar.click((0, 80), NEW_TAB);

    tabs[1].active = false;
    tabs[2].active = true;
    bar.tabs(&tabs);
    for scroll in [Some((12345, 67890)), None] {
        bar.event(Event::ActivePaneScroll(scroll));
        bar.render(1, 99);
        assert_eq!(bar.regions(), expected);
        bar.click((0, 67), switch(4));
    }
}

#[test]
fn cutout_shows_scroll_when_two_tabs_fit_on_each_side() {
    for columns in [99, 104] {
        let mut bar = Bar::new();
        bar.mode(&cutout(36, 50));
        let mut tabs = named_tabs(&["one", "two", "three", "four"], "vertical");
        tabs[1].active_swap_layout_name = Some("vertical".into());
        tabs[2].active_swap_layout_name = Some("base".into());
        bar.tabs(&tabs);
        bar.render(1, columns);
        let expected = bar.regions().to_vec();
        tabs[0].active = false;
        tabs[2].active = true;
        bar.tabs(&tabs);
        bar.event(Event::ActivePaneScroll(Some((2, 20))));
        let rows = bar.render(1, columns);
        assert!(rows[0].contains("[ SCROLL 2/20 ]"), "{rows:?}");
        assert!(shows_all(&bar, &rows, 4));
        assert_eq!(bar.regions(), expected);
        bar.click(bar.start(Target::Tab(3)), switch(4));
        bar.click(bar.start(Target::NewTab), NEW_TAB);
    }
}

#[test]
fn cutout_keeps_targets_with_scroll_or_shared_layout_keys() {
    for height in [1, 3] {
        let mut bar = Bar::new();
        bar.mode(&tall_cutout(50, 70, height));
        let mut tabs = grouped_tabs_with_layout();
        let layout = if height == 1 {
            "VERTICAL"
        } else {
            "HORIZONTAL"
        };
        tabs[1].active_swap_layout_name = Some(layout.into());
        if height == 1 {
            bar.event(Event::ActivePaneScroll(Some((2, 20))));
        } else {
            bar.event(Event::InitialKeybinds(swap_keybinds()));
        }
        bar.tabs(&tabs);
        let rows = bar.render(height, 140);
        assert!(rows
            .concat()
            .contains(if height == 1 { "SCROLL" } else { "BASE" }));
        let expected = tab_regions(&bar);
        tabs[0].active = false;
        tabs[1].active = true;
        bar.tabs(&tabs);
        let rows = bar.render(height, 140);
        assert!(rows.concat().contains(layout));
        assert_eq!(tab_regions(&bar), expected);
    }
}

#[test]
fn cutout_narrow_button_shows_sync_on_return() {
    let mut bar = Bar::new();
    bar.mode(&cutout(30, 46));
    let mut tabs = eight_tabs();
    tabs[0].name = "server".into();
    tabs[0].is_sync_panes_active = true;
    for active in [0, 1, 0] {
        tabs[0].active = active == 0;
        tabs[1].active = active == 1;
        bar.tabs(&tabs[..4]);
        let rows = bar.render(1, 70);
        assert_eq!(title(&bar, &rows, 0), ["se… SYNC"]);
        assert_eq!(bar.at(Target::Tab(0)).1, 10..20);
    }
}

#[test]
fn cutout_narrow_button_keeps_pending_bell_after_flash() {
    let mut bar = Bar::new();
    bar.mode(&tall_cutout(26, 44, 2));
    let mut tabs = eight_tabs();
    tabs[0] = tab(0, "build", false);
    tabs[0].is_fullscreen_active = true;
    tabs[0].has_bell_notification = true;
    tabs[1].active = true;
    for flashing in [true, false] {
        tabs[0].is_flashing_bell = flashing;
        bar.tabs(&tabs[..4]);
        let rows = bar.render(2, 70);
        let lines = title(&bar, &rows, 0);
        assert_eq!(lines[0], "build");
        assert!(lines[1].ends_with("[!]"), "{rows:?}");
        assert_eq!(bar.at(Target::Tab(0)).1, 6..16);
    }
}

#[test]
fn cutout_overflow_follows_focus_across_separate_bars() {
    let mut history = Vec::new();
    // The first and last bars each have one marker. In the middle both sides have
    // exactly 20 columns left after their markers.
    for (active, start) in [
        (0, 0),
        (3, 0),
        (4, 1),
        (1, 1),
        (6, 3),
        (3, 3),
        (2, 2),
        (0, 0),
    ] {
        let mut bar = Bar::new();
        bar.mode(&cutout(36, 50));
        history.retain(|&index| index != active);
        let mut tabs: Vec<_> = (0..7)
            .map(|i| {
                let mut tab = grouped(tab(i, &format!("tab{i}"), i == active), 1, "work");
                tab.focus_history_rank = history.iter().position(|&index| index == i);
                tab
            })
            .collect();
        let mut outside = grouped(tab(7, "other", false), 2, "play");
        outside.focus_history_rank = Some(history.len());
        tabs.push(outside);
        bar.tabs(&tabs);
        let rows = bar.render(1, 80);
        for i in start..start + 4 {
            assert_eq!(title(&bar, &rows, i), [format!("tab{i}")], "{rows:?}");
        }
        let row = &rows[0];
        assert_eq!(row.contains('←'), start > 0);
        assert_eq!(row.contains('→'), start < 3);
        if start > 0 {
            assert!(row.contains(&format!("← +{start}")));
            bar.click((0, 10), switch(start as u32));
        }
        if start < 3 {
            assert!(row.contains(&format!("+{} →", 3 - start)));
            bar.click((0, 75), switch(start as u32 + 5));
        }
        history.push(active);
    }
}

#[test]
fn cutout_shared_bar_keeps_each_viewers_overflow_range() {
    let mut bar = Bar::new();
    bar.mode(&cutout(36, 50));
    let mut tabs = eight_tabs();
    tabs[0].active = false;
    tabs[3].active = true;
    // Both viewers reached tab 3 from a different end of the strip.
    tabs[0].focus_history_rank = Some(0);
    bar.tabs(&tabs);
    let first = bar.raw(1, 80);
    assert!(first.contains("+4 →"));
    tabs[0].focus_history_rank = None;
    tabs[7].focus_history_rank = Some(0);
    bar.0.update(OTHER, Event::TabUpdate(tabs)).unwrap();
    let other = bar.draw_for(OTHER, 80);
    assert!(other.contains("← +3") && other.contains("+1 →"));
    assert_eq!(bar.raw(1, 80), first);
    bar.click((0, 75), switch(5));
    bar.0.expect(switch(8), TypedReply::Unit(())).unwrap();
    bar.0
        .update(OTHER, Event::Mouse(Mouse::LeftClick(0, 75)))
        .unwrap();
    bar.0.verify().unwrap();
    bar.retire(OTHER);
    assert!(!bar.0.plugin().focus_history.contains_key(&viewer(&OTHER)));
}

#[test]
fn cutout_recomputes_capacity_after_resize_and_changes_in_marker_digits() {
    let mut bar = Bar::new();
    bar.mode(&cutout(30, 46));
    let mut tabs = eight_tabs();
    bar.tabs(&tabs[..4]);
    let rows = bar.render(1, 70);
    assert!(shows_all(&bar, &rows, 4));
    for i in 0..4 {
        assert_eq!(bar.at(Target::Tab(i)).1.len(), MIN_TAB_WIDTH);
    }
    assert!(bar.render(1, 69)[0].contains("+1 →"));
    assert!(bar.render(1, 70)[0].contains("tab3"));
    bar.tabs(&tabs[..5]);
    assert!(bar.render(1, 70)[0].contains("+2 →"));

    bar.mode(&cutout(36, 50));
    tabs.extend((8..14).map(|i| tab(i, "more", false)));
    for (count, hidden, width) in [(13, 9, 6), (14, 11, 7), (13, 9, 6)] {
        bar.tabs(&tabs[..count]);
        let rows = bar.render(1, 80);
        assert!(rows[0].contains(&format!("+{hidden} →")), "{rows:?}");
        assert_eq!(bar.at(Target::Tab(count - hidden)).1, 76 - width..76);
    }
    // With no history, show the earliest range containing the active tab.
    tabs[0].active = false;
    tabs[5].active = true;
    bar.tabs(&tabs[..7]);
    let rows = bar.render(1, 80);
    assert!(
        rows[0].contains("← +2") && rows[0].contains("+1 →"),
        "{rows:?}"
    );
    tabs.swap(0, 5);
    tabs[0].position = TabPosition::new(0);
    tabs[5].position = TabPosition::new(5);
    tabs[5].focus_history_rank = Some(0);
    bar.tabs(&tabs[..7]);
    let rows = bar.render(1, 80);
    assert_eq!(title(&bar, &rows, 0), ["tab5"]);
    assert!(rows[0].contains("+3 →"));
}

#[test]
fn cutout_tabs_fill_both_sides_and_controls_stay_right() {
    check_filled_sides(1);
}

#[test]
fn cutout_tabs_fill_two_rows_on_both_sides() {
    check_filled_sides(2);
}

#[test]
fn cutout_tabs_fill_three_rows_on_both_sides() {
    check_filled_sides(3);
}

/// Checks tabs or groups beside a cutout that crosses this many rows.
fn check_filled_sides(crossed: usize) {
    let mut bar = Bar::new();
    for (grouped_tabs, scroll) in [(false, false), (true, false), (false, true), (true, true)] {
        bar.event(Event::ActivePaneScroll(scroll.then_some((2, 20))));
        for (columns, gap) in [(127, 55..72), (100, 40..60), (160, 71..88)] {
            // The font's arrows make no difference beside a cutout.
            let mut info = mode(false);
            info.session_name = Some(SessionName::from("session"));
            let colors = &mut info.style.colors;
            colors.text_unselected.background = PaletteColor::EightBit(1);
            colors.ribbon_unselected.background = PaletteColor::EightBit(2);
            colors.ribbon_unselected.emphasis_1 = PaletteColor::EightBit(4);
            colors.ribbon_selected.background = PaletteColor::EightBit(3);
            info.top_cutout = Some(CutoutColumns {
                start: gap.start,
                end: gap.end,
                rows: crossed,
            });
            bar.mode(&info);
            for (count, length) in [1, 2, 3, 5, 9, 30]
                .into_iter()
                .flat_map(|count| (1..50).step_by(6).map(move |length| (count, length)))
            {
                for active in [0, count / 2, count - 1] {
                    let tabs: Vec<_> = (0..count)
                        .map(|index| {
                            let tab = tab(index, &"n".repeat(length), index == active);
                            let name = tab.name.clone();
                            let id = if grouped_tabs { index as u32 } else { 0 };
                            grouped(tab, id, &name)
                        })
                        .collect();
                    bar.tabs(&tabs);
                    let rows = crossed.max(if grouped_tabs { 2 } else { 1 });
                    let drawn = bar.cells(rows, columns);
                    let groups = grouped_tabs && count > 1;
                    // Groups have one row. Whatever has one line is in the middle row.
                    let height = if groups { 1 } else { crossed };
                    let cells = &drawn[(height - 1) / 2];
                    let row = text(cells);
                    let case = format!(
                        "{count} tabs of {length}, {active} active, {columns} columns, {crossed} rows: {row:?}"
                    );
                    for row in drawn.iter().take(crossed) {
                        let row = text(row);
                        assert!(row.chars().count() < columns, "{case}");
                        let hidden: String = row.chars().take(gap.end).skip(gap.start).collect();
                        assert!(hidden.trim().is_empty(), "{case}");
                        assert!(!row.contains(ARROW), "{case}");
                    }
                    // Every tile and the button take all the rows of their strip. The host name does
                    // so only without the session name under it.
                    let regions = bar.regions();
                    for region in regions
                        .iter()
                        .filter(|region| region.row == 0 && region.target != Target::HostName)
                    {
                        assert!(
                            (1..height).all(|row| regions.contains(&Region {
                                row,
                                ..region.clone()
                            })),
                            "{case}"
                        );
                    }

                    let plus = if groups {
                        Target::NewGroup
                    } else {
                        Target::NewTab
                    };
                    let regions = bar.regions();
                    let plus = regions
                        .iter()
                        .find(|region| region.row == 0 && region.target == plus)
                        .cloned()
                        .unwrap_or_else(|| panic!("no button: {case}"));
                    let status = "[ SCROLL 2/20 ]";
                    let end = columns - 1 - MIN_SLOT;
                    assert_eq!(plus.columns.end, end, "{case}");
                    let middle = text(&drawn[(crossed - 1) / 2]);
                    assert!(!scroll || middle.ends_with(status), "{case}");

                    let [left, right] = sides_of(&bar, &gap);
                    assert!(!left.is_empty() || !right.is_empty(), "{case}");
                    // Without arrows, the window tells neighbors apart by their button marks. Only
                    // the active one has another color.
                    let raw = bar.raw(rows, columns);
                    let marked = faces(raw.split("\r\n").nth((height - 1) / 2).unwrap());
                    assert_eq!(marked.len(), left.len() + right.len() + 1, "{case}");
                    for tile in left.iter().chain(&right).chain([&plus]) {
                        let selected = if groups {
                            Target::Group(active)
                        } else {
                            Target::Tab(active)
                        };
                        let color = if tile.target == selected {
                            "48;5;3"
                        } else {
                            "48;5;2"
                        };
                        assert!(
                            cells[tile.columns.clone()]
                                .iter()
                                .all(|cell| cell.1.contains(color)),
                            "{case}"
                        );
                    }
                    // No side stays empty while a tab is hidden, unless it is too short for a marker
                    // and a tab with a shortened name.
                    let hidden = row.contains(['←', '→']);
                    let roomy = plus.columns.start - gap.end >= 24;
                    assert!(
                        !hidden || !roomy || (!left.is_empty() && !right.is_empty()),
                        "{case}"
                    );
                    assert!(
                        right.is_empty() || right[0].columns.start == gap.end,
                        "{case}"
                    );
                    for (tiles, end) in [(left, gap.start), (right, plus.columns.start)] {
                        assert!(
                            tiles
                                .windows(2)
                                .all(|pair| pair[0].columns.end == pair[1].columns.start),
                            "{case}"
                        );
                        // A marker on its own keeps its width.
                        let marker = |region: &Region| {
                            text(&cells[region.columns.clone()]).contains(['←', '→'])
                        };
                        if tiles.iter().all(marker) {
                            continue;
                        }
                        if let Some(last) = tiles.last() {
                            assert_eq!(last.columns.end, end, "{case}");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn only_rows_beside_a_cutout_lose_their_arrows() {
    let mut bar = Bar::new();
    let tabs: Vec<_> = (0..30)
        .map(|index| {
            let group = index as u32 / 2;
            grouped(tab(index, "title", index == 15), group, "group")
        })
        .collect();
    for (groups, rows) in [(true, 3), (false, 3)] {
        let mut info = mode(false);
        info.tab_groups = Some(groups);
        bar.tabs(&tabs);
        for crossed in 0..=rows {
            info.top_cutout = (crossed > 0).then_some(CutoutColumns {
                start: 40,
                end: 57,
                rows: crossed,
            });
            bar.mode(&info);
            let drawn = bar.render(rows, 100);
            assert!(drawn.concat().contains('→'), "a marker: {drawn:?}");
            for (row, text) in drawn.iter().enumerate() {
                assert_eq!(text.contains(ARROW), row >= crossed, "{crossed}: {text}");
            }
        }
    }
}

/// Leaving fullscreen must not change which tabs, groups and buttons look highlighted.
#[test]
fn cutout_tiles_have_the_colors_of_a_plain_bar() {
    let targets = [
        Target::Group(0),
        Target::Group(1),
        Target::Group(2),
        Target::NewGroup,
        Target::Tab(0),
        Target::Tab(1),
        Target::Tab(2),
        Target::Tab(3),
        Target::NewTab,
    ];
    for (arrow_fonts, dimmed) in [(false, false), (false, true), (true, false), (true, true)] {
        for active in 0..4 {
            let mut bars =
                [None, Some((60, 77, 1)), Some((60, 77, 3)), Some((0, 0, 3))].map(|gap| {
                    let mut info = mode(arrow_fonts);
                    info.session_dimmed = Some(dimmed);
                    let colors = &mut info.style.colors;
                    colors.ribbon_unselected.background = PaletteColor::EightBit(2);
                    colors.ribbon_unselected.emphasis_1 = PaletteColor::EightBit(4);
                    colors.ribbon_selected.background = PaletteColor::EightBit(3);
                    info.top_cutout =
                        gap.map(|(start, end, rows)| CutoutColumns { start, end, rows });
                    let mut bar = Bar::new();
                    bar.mode(&info);
                    let mut tabs: Vec<_> = (0..4)
                        .map(|index| grouped(tab(index, "tab", index == active), 0, "first"))
                        .collect();
                    tabs.push(grouped(tab(4, "tab", false), 1, "second"));
                    tabs.push(grouped(tab(5, "tab", false), 2, "third"));
                    bar.tabs(&tabs);
                    bar
                });
            let mut colors = |hovered: Option<Target>| {
                bars.each_mut().map(|bar| {
                    bar.raw(3, 160);
                    // The last column is free.
                    bar.hover(hovered.map_or((0, 159), |target| bar.start(target)));
                    let drawn = bar.cells(3, 160);
                    targets.map(|target| {
                        let (row, columns) = bar.at(target);
                        // After an arrow, if there is one.
                        let style = &drawn[row][columns.start + 1].1;
                        style.split_once("48;").unwrap().1.to_owned()
                    })
                })
            };
            for hovered in [None].into_iter().chain(targets.map(Some)) {
                let [plain, others @ ..] = colors(hovered);
                for other in others {
                    assert_eq!(plain, other, "{arrow_fonts} {dimmed} {active} {hovered:?}");
                }
                if !arrow_fonts && !dimmed {
                    for (target, color) in targets.iter().zip(&plain) {
                        let selected = [Target::Group(0), Target::Tab(active)].contains(target);
                        let expected = if selected {
                            "5;3"
                        } else if hovered == Some(*target) {
                            "5;4"
                        } else {
                            "5;2"
                        };
                        assert_eq!(color, expected, "{target:?} {hovered:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn cutout_hints_wider_than_the_status_columns_give_way() {
    let mut bar = Bar::new();
    bar.tabs(&[tab(0, "A", true), tab(1, "B", false)]);
    bar.mode(&cutout(55, 72));
    bar.event(Event::ActivePaneScroll(Some((2, 20))));
    let hint = |text: &str| StyledText {
        text: text.into(),
        indices: vec![],
    };
    let (long, short) = ("L".repeat(16), "S".repeat(15));
    for (versions, shown) in [
        (vec![&long, &short], short.as_str()),
        (vec![&long], "[ SCROLL 2/20 ]"),
    ] {
        bar.0
            .expect(
                PluginCommand::SetTimeout(FractionalSeconds::new(5.0)),
                TypedReply::Unit(()),
            )
            .unwrap();
        bar.event(Event::HintText(
            versions
                .iter()
                .map(|text| (text.len(), hint(text)))
                .collect(),
        ));
        let row = &bar.render(1, 127)[0];
        assert_eq!(row.find(shown), Some(126 - shown.len()), "{row}");
        assert_eq!(bar.at(Target::NewTab).1.end, 126 - shown.len());
        assert!(!row.contains("LLL"), "{row}");
    }
}

/// A plain row takes the columns of a hint from the tabs and the button. When a window leaves the
/// screen with the notch, the version for the columns beside it must not cost it any of them.
#[test]
fn cutout_hint_that_is_short_is_not_shown_in_a_plain_row() {
    let hint = |text: &str| {
        let hint = StyledText {
            text: text.into(),
            indices: vec![],
        };
        (text.len(), hint)
    };
    let (long, short) = (" [ SUSPENDED ] <ENTER> resume", "<ENTER> resume");
    let plain = ModeInfo {
        top_cutout: None,
        ..cutout(55, 72)
    };
    let [mut usual, mut left_a_cutout] = [vec![long], vec![long, short]].map(|versions| {
        let beside = versions.len() > 1;
        let mut bar = Bar::new();
        bar.tabs(&[tab(0, "editor", true), tab(1, "server", false)]);
        if beside {
            bar.mode(&cutout(55, 72));
        } else {
            bar.mode(&plain);
        }
        bar.0
            .expect(
                PluginCommand::SetTimeout(FractionalSeconds::new(5.0)),
                TypedReply::Unit(()),
            )
            .unwrap();
        bar.event(Event::HintText(versions.into_iter().map(hint).collect()));
        assert!(bar.render(1, 127)[0].contains(short));
        assert_eq!(bar.render(1, 127)[0].contains(long), !beside);
        bar.mode(&plain);
        bar
    });
    let mut hinted = 0;
    for columns in 30..=100 {
        let row = usual.render(1, columns);
        hinted += usize::from(row[0].contains(long));
        assert_eq!(left_a_cutout.render(1, columns), row, "{columns}");
    }
    assert!((1..71).contains(&hinted), "{hinted}");
}

/// A window that attaches reports its notch after its first frame, so the short version of a hint
/// comes when the plain ones are on screen, and stays its own five seconds.
#[test]
fn cutout_hint_that_is_short_replaces_a_plain_one() {
    let mut bar = Bar::new();
    bar.tabs(&[tab(0, "editor", true), tab(1, "server", false)]);
    bar.mode(&ModeInfo {
        top_cutout: None,
        ..cutout(55, 72)
    });
    let (long, short) = (" [ SUSPENDED ] <ENTER> resume", "<ENTER> resume");
    bar.hint(long.len(), long);
    assert!(bar.render(1, 127)[0].contains(long));
    bar.mode(&cutout(55, 72));
    assert!(!bar.render(1, 127)[0].contains(short));
    bar.hint(short.len(), short);
    bar.timer();
    let row = &bar.render(1, 127)[0];
    assert_eq!(row.find(short), Some(126 - short.len()), "{row}");
    bar.timer();
    assert!(!bar.render(1, 127)[0].contains(short));
}

/// Beside a notch the window can move a hint into the next row, which only has the bar's color.
#[test]
fn cutout_hints_have_the_background_of_the_bar() {
    let mut bar = Bar::new();
    bar.tabs(&[tab(0, "A", true)]);
    bar.hint(4, "HINT");
    let hint = Text::new("HINT").color_indices(0, vec![0]);
    let hint = serialize_text(&hint.color_indices(4, vec![2]).opaque());
    for rows in 1..=3 {
        bar.mode(&tall_cutout(30, 50, rows));
        assert!(bar.raw(rows, 100).contains(&hint), "{rows}");
    }
}

#[test]
fn cutout_shortens_a_long_first_tab_to_use_the_left_side() {
    let mut bar = Bar::new();
    let long = "a-long-name-that-does-not-fit-on-the-left";
    bar.mode(&cutout(30, 47));
    bar.tabs(&[tab(0, long, false), tab(1, "second", true)]);
    let row = &bar.render(1, 127)[0];
    let left: String = row.chars().take(30).collect();
    assert!(
        left.contains(" a-long-name-that") && left.contains('…'),
        "{row}"
    );
    assert_eq!(bar.at(Target::Tab(0)), (0, 10..30));
    assert_eq!(bar.start(Target::Tab(1)), (0, 47));
    // On its own it still fills the left side.
    bar.tabs(&[tab(0, long, true)]);
    let rows = bar.render(1, 127);
    assert_eq!(bar.at(Target::Tab(0)), (0, 10..30));
    assert_eq!(title(&bar, &rows, 0), [ellipsize(long, 18)]);
}

#[test]
fn cutout_widened_tabs_react_across_their_whole_width() {
    let mut bar = Bar::new();
    let mut info = cutout(55, 72);
    info.capabilities.arrow_fonts = false;
    bar.mode(&info);
    let long = "n".repeat(20);
    bar.tabs(&[
        tab(0, &long, true),
        tab(1, "B", false),
        tab(2, &long, false),
        tab(3, "D", false),
    ]);
    bar.raw(1, 127);
    for (index, end) in [(1, 55), (3, bar.start(Target::NewTab).1)] {
        let (_, columns) = bar.at(Target::Tab(index));
        assert_eq!(columns.end, end);
        assert!(columns.len() > 6);
        for column in [columns.start, columns.end - 1] {
            bar.click((0, column), switch(index as u32 + 1));
            assert!(bar.hover((0, column)));
            bar.raw(1, 127);
            assert_eq!(bar.0.plugin().hovered, Some(Target::Tab(index)));
            assert!(bar.hover((0, 60)));
            bar.raw(1, 127);
        }
    }
    for column in 55..72 {
        bar.click_does_nothing((0, column));
    }
}

#[test]
fn cutout_narrow_fallback_keeps_short_titles_that_fit_without_markers() {
    for (active, gap, button) in [
        (0, 14..30, true),
        (2, 16..32, true),
        (0, 16..35, true),
        (0, 16..38, false),
    ] {
        let mut bar = Bar::new();
        let mut info = cutout(gap.start, gap.end);
        info.session_name = None;
        bar.mode(&info);
        bar.tabs(&[0, 1, 2].map(|i| tab(i, "zsh", i == active)));
        let row = &bar.render(1, 44)[0];
        assert_eq!(row.matches("zsh").count(), 3, "{row}");
        assert!(!row.contains(['←', '→']), "{row}");
        assert_eq!(bar.drawn(Target::NewTab), button, "{row}");
        for i in 0..3 {
            let (_, columns) = bar.at(Target::Tab(i));
            assert!(
                columns.end <= gap.start || columns.start >= gap.end,
                "{row}"
            );
            if i != active {
                bar.click((0, columns.start), switch(i as u32 + 1));
            }
        }
    }
}

#[test]
fn cutout_keeps_an_overflow_marker_on_the_other_side_of_the_active_tab() {
    let mut bar = Bar::on("a-long-hostname");
    let mut info = cutout(12, 26);
    info.capabilities.arrow_fonts = false;
    bar.mode(&info);
    // Neither side has room for both a tab and a marker.
    for active in [0, 5, 11] {
        let tabs: Vec<_> = (0..12)
            .map(|index| tab(index, "a-long-tab-name", index == active))
            .collect();
        bar.tabs(&tabs);
        let row = &bar.render(1, 40)[0];
        assert!(bar.drawn(Target::Tab(active)), "{row}");
        assert!(row.contains(['←', '→']), "{row}");
    }
}

#[test]
fn cutout_keeps_the_wider_marker_if_only_that_one_fits() {
    let mut bar = Bar::new();
    bar.mode(&cutout(23, 34));
    // The active tab fits only on the left, where nothing fits before it.
    let mut tabs: Vec<_> = (0..9)
        .map(|index| tab(index, "implementation", index == 4))
        .collect();
    tabs[4].is_fullscreen_active = true;
    bar.tabs(&tabs);
    let row = &bar.render(1, 47)[0];
    assert!(bar.at(Target::Tab(4)).1.end <= 23, "{row}");
    assert!(row.contains("+4 →"), "{row}");
}

/// The active name fits on the narrow side only above its flags, not shortened beside them.
#[test]
fn cutout_rows_keep_an_overflow_marker_beside_a_wrapped_name_with_flags() {
    for (hostname, rows, columns, gap, count) in [
        ("a-long-hostname", 3, 63, 21..40, 2),
        ("zeus", 2, 68, 21..45, 6),
    ] {
        let mut bar = Bar::on(hostname);
        bar.mode(&tall_cutout(gap.start, gap.end, rows));
        let mut tabs: Vec<_> = (0..count)
            .map(|index| tab(index, "payments worker", index == 0))
            .collect();
        tabs[0].is_fullscreen_active = true;
        tabs[0].has_bell_notification = true;
        bar.tabs(&tabs);
        let drawn = bar.render(rows, columns);
        assert!(bar.drawn(Target::Tab(0)), "{drawn:?}");
        assert!(
            (1..count).any(|index| bar.drawn(Target::Tab(index))),
            "{drawn:?}"
        );
    }
}

/// The new tab is often the last one, after others with long titles.
#[test]
fn cutout_splits_long_titles_proportionally_around_asymmetric_gaps() {
    let mut bar = Bar::new();
    let long = "n".repeat(NAME_CAP);
    let mut tabs: Vec<_> = (0..4).map(|index| tab(index, &long, false)).collect();
    tabs.push(tab(4, "zsh", true));
    bar.tabs(&tabs);
    for (columns, gap, on_left) in [(142, 55..72, 2), (107, 29..46, 1), (113, 59..76, 3)] {
        bar.mode(&cutout(gap.start, gap.end));
        let row = &bar.render(1, columns)[0];
        assert!(bar.at(Target::Tab(4)).1.start >= gap.end, "{row}");
        assert_eq!(bar.at(Target::Tab(on_left - 1)).1.end, gap.start, "{row}");
        assert_eq!(bar.at(Target::Tab(on_left)).1.start, gap.end, "{row}");
        assert!(!row.contains(['←', '→']) && row.contains("nn…"), "{row}");
    }
}

#[test]
fn cutout_drops_a_session_name_that_leaves_no_room_for_a_tab_and_a_marker() {
    let mut bar = Bar::new();
    let mut info = cutout(55, 72);
    bar.tabs(&[tab(0, "A", true)]);
    for (length, shown) in [(27, true), (28, false), (47, false)] {
        let name = "s".repeat(length);
        info.session_name = Some(SessionName::from(name.as_str()));
        bar.mode(&info);
        let row = &bar.render(1, 127)[0];
        assert_eq!(row.contains(&name), shown, "{row}");
        assert_eq!(bar.at(Target::NewTab).1.end, 111, "{row}");
    }
}

/// The text of a tab, line by line and without the space around it.
fn title(bar: &Bar, rows: &[String], index: usize) -> Vec<String> {
    let regions = bar.regions().iter();
    regions
        .filter(|region| region.target == Target::Tab(index))
        .map(|region| {
            let Range { start, end } = region.columns;
            let text: String = rows[region.row].chars().take(end).skip(start).collect();
            text.trim_matches([' ', ARROW]).to_owned()
        })
        .collect()
}

/// Every line is in the middle of its button to within a column, even one that is shorter than the
/// widest.
#[test]
fn cutout_titles_are_centered_to_the_column() {
    let names = [
        "a",
        "two words",
        "review the pull request",
        "zsh",
        "one two three",
    ];
    let mut wrapped = false;
    for (columns, height, count) in (40..150)
        .flat_map(|columns| (1..5).map(move |height| (columns, height)))
        .flat_map(|(columns, height)| (1..=names.len()).map(move |count| (columns, height, count)))
    {
        let mut bar = Bar::new();
        let gap = columns / 2 - 8;
        bar.mode(&tall_cutout(gap, gap + 16, height));
        let tabs: Vec<_> = (0..count)
            .map(|index| tab(index, names[index], index == 0))
            .collect();
        bar.tabs(&tabs);
        let rows = bar.render(height, columns);
        for region in bar.regions() {
            let Range { start, end } = region.columns;
            let face: String = rows[region.row].chars().take(end).skip(start).collect();
            let text = face.trim();
            if text.is_empty() {
                continue;
            }
            let left = face.len() - face.trim_start().len();
            let right = face.len() - face.trim_end().len();
            assert!(left.abs_diff(right) <= 1, "{columns}x{height}: {face:?}");
            wrapped |= text == "pull request";
        }
    }
    assert!(wrapped);
}

/// The window keeps the two lines of the names in their rows, also beside groups and tabs.
#[test]
fn cutout_breadcrumb_is_clickable_in_the_row_of_its_text() {
    for (height, groups, clickable) in [
        (1, false, 0),
        (2, true, 1),
        (3, true, 1),
        (4, true, 2),
        (5, true, 2),
    ] {
        let mut bar = Bar::new();
        let mut info = nested(mode(true));
        info.top_cutout = tall_cutout(60, 76, height).top_cutout;
        bar.mode(&info);
        bar.tabs(&[
            grouped(tab(0, "main", true), 0, "work"),
            grouped(tab(1, "other", false), u32::from(groups), "play"),
        ]);
        let rows = bar.render(height, 140);
        let shown = (0..height).filter(|row| rows[*row].contains("(parent"));
        assert_eq!(shown.collect::<Vec<_>>(), [clickable]);
        let column = bar.at(Target::HostSession).1.start + 1;
        for row in 0..height {
            if row == clickable {
                bar.click((row, column), PluginCommand::FocusHostSession);
            } else {
                bar.click_does_nothing((row, column));
            }
        }
    }
}

#[test]
fn cutout_rows_wrap_only_the_titles_that_need_it() {
    let mut bar = Bar::new();
    bar.mode(&tall_cutout(40, 57, 2));
    let long = "implement notch mode layout";
    bar.tabs(&[
        tab(0, "short", false),
        tab(1, long, true),
        tab(2, "review the pull request", false),
        tab(3, "zsh", false),
    ]);
    // Everything fits on one line, so nothing wraps.
    let rows = bar.render(2, 175);
    assert_eq!(title(&bar, &rows, 1), [long, ""]);
    assert_eq!(title(&bar, &rows, 2), ["review the pull request", ""]);
    // Less room wraps the long titles between words, and the short ones stay whole.
    let rows = bar.render(2, 105);
    assert_eq!(title(&bar, &rows, 0), ["short", ""]);
    assert_eq!(title(&bar, &rows, 1).join(" "), long);
    assert_eq!(title(&bar, &rows, 2), ["review the", "pull request"]);
    assert_eq!(title(&bar, &rows, 3), ["zsh", ""]);
    assert!(rows.iter().all(|row| !row.contains('…')), "{rows:?}");
    // One row has no room for all of them.
    bar.mode(&cutout(40, 57));
    let row = &bar.render(1, 105)[0];
    assert!(row.contains(['…', '←', '→']), "{row}");
}

#[test]
fn cutout_rows_wrap_within_each_buttons_share() {
    let mut bar = Bar::new();
    bar.mode(&tall_cutout(56, 73, 2));
    let long = "a rather long title here";
    // Each button on the left has 23 columns for its title.
    bar.tabs(&[
        tab(0, "build the native window", false),
        tab(1, "watch the test suite run", false),
        tab(2, long, true),
    ]);
    let rows = bar.render(2, 110);
    assert_eq!(title(&bar, &rows, 2), [long, ""], "{rows:?}");
    assert_eq!(title(&bar, &rows, 0), ["build the native window", ""]);
    assert_eq!(title(&bar, &rows, 1), ["watch the test", "suite run"]);
}

#[test]
fn cutout_rows_keep_the_title_readable_beside_a_long_flag() {
    let mut bar = Bar::new();
    let names = [
        "fix a",
        "bbbbb bbbbb",
        "ccccc ccccc",
        "ddddd ddddd",
        "eeeee eeeee",
    ];
    let mut tabs: Vec<_> = (0..names.len())
        .map(|index| tab(index, names[index], index == 1))
        .collect();
    tabs[0].is_fullscreen_active = true;
    bar.tabs(&tabs);
    for columns in 60..140 {
        let gap = columns / 2 - 8;
        bar.mode(&tall_cutout(gap, gap + 16, 2));
        let rows = bar.render(2, columns);
        let shown = title(&bar, &rows, 0).join(" ");
        assert!(
            shown.contains("fix a") || shown.contains('←'),
            "{columns}: {rows:?}"
        );
    }
}

#[test]
fn cutout_rows_split_a_word_before_they_shorten_a_title() {
    let mut bar = Bar::new();
    bar.mode(&tall_cutout(24, 40, 2));
    bar.tabs(&[tab(0, "a supercalifragilistic", true), tab(1, "b", false)]);
    let rows = bar.render(2, 64);
    assert_eq!(
        title(&bar, &rows, 0).concat(),
        "a supercalifragilistic",
        "{rows:?}"
    );
}

#[test]
fn cutout_rows_react_over_the_whole_button() {
    let mut bar = Bar::new();
    let mut info = tall_cutout(55, 72, 2);
    info.capabilities.arrow_fonts = false;
    bar.mode(&info);
    bar.tabs(&[
        tab(0, "first", true),
        tab(1, "second", false),
        tab(2, "third", false),
    ]);
    bar.raw(2, 127);
    for row in 0..2 {
        let (_, columns) = bar.at(Target::Tab(1));
        bar.click((row, columns.start), switch(2));
        assert!(bar.hover((row, columns.end - 1)));
        bar.raw(2, 127);
        assert_eq!(bar.0.plugin().hovered, Some(Target::Tab(1)));
        assert!(bar.hover((row, 60)));
        bar.raw(2, 127);
        let (_, plus) = bar.at(Target::NewTab);
        bar.click((row, plus.start), NEW_TAB);
        bar.click_does_nothing((row, 60));
    }
}

#[test]
fn groups_take_the_first_cutout_row_and_tabs_the_others() {
    let mut bar = Bar::new();
    let names = ["wrap these tab titles", "keep them beside it"];
    let mut tabs: Vec<_> = (0..2)
        .map(|index| grouped(tab(index, names[index], index == 0), 0, "work"))
        .collect();
    tabs.push(grouped(tab(2, "other", false), 1, "play"));
    bar.tabs(&tabs);
    for height in 1..=3 {
        bar.mode(&tall_cutout(20, 37, height));
        let rows = bar.render(height.max(2), 60);
        assert_eq!(rows.len(), height.max(2));
        let clear = |row: &String| row.chars().take(37).skip(20).all(|c| c == ' ');
        assert!(rows.iter().take(height).all(clear), "{rows:?}");
        assert_eq!(bar.at(Target::Group(0)).0, 0);
        assert!(rows[0].contains(" work ") && rows[0].contains(" play "));
        let titles = [title(&bar, &rows, 0), title(&bar, &rows, 1)];
        // One line for each row below the groups, and only the first row has the host name.
        assert_eq!(titles[0].len(), (height - 1).max(1), "{rows:?}");
        assert!(rows[1..].iter().all(|row| !row.contains("host")));
        if height == 3 {
            assert_eq!(titles[0].join(" "), names[0], "{rows:?}");
            assert_eq!(titles[1].join(" "), names[1], "{rows:?}");
        }
    }
}

/// The columns of a text that a row has once.
fn columns_of(row: &str, text: &str) -> Range<usize> {
    let (before, after) = row
        .split_once(text)
        .unwrap_or_else(|| panic!("{text}: {row:?}"));
    assert!(!after.contains(text), "{text}: {row:?}");
    let start = before.chars().count();
    start..start + text.chars().count()
}

/// Whether two texts have the same middle. They are half a column apart if only one width is odd.
fn centered(first: &Range<usize>, second: &Range<usize>) -> bool {
    (first.start + first.end).abs_diff(second.start + second.end) <= 1
}

/// A bar beside a tall cutout with a session name and a swap layout with its keys.
fn bar_with_ends(hostname: &str, session: &str, layout: &str, info: &ModeInfo) -> Bar {
    let mut bar = Bar::on(hostname);
    bar.event(Event::InitialKeybinds(swap_keybinds()));
    let mut info = info.clone();
    info.session_name = Some(SessionName::from(session));
    bar.mode(&info);
    let mut active = tab(0, "main", true);
    active.active_swap_layout_name = Some(layout.into());
    bar.tabs(&[active, tab(1, "other", false)]);
    bar
}

#[test]
fn cutout_rows_center_the_names_and_the_swap_layout_in_two_lines() {
    for (height, above, below) in [(2, 0, 1), (3, 0, 1), (4, 1, 2), (5, 1, 2)] {
        for (host, session) in [("zeus", "a-long-session"), ("a-long-hostname", "yinz")] {
            for (name, layout) in [("base", " BASE "), ("horizontal", " HORIZONTAL ")] {
                for arrow_fonts in [false, true] {
                    let mut info = tall_cutout(60, 77, height);
                    info.capabilities.arrow_fonts = arrow_fonts;
                    let mut bar = bar_with_ends(host, session, name, &info);
                    let rows = bar.render(height, 140);
                    assert_eq!(rows.len(), height);
                    let session = format!("({session})");
                    let left = [
                        columns_of(&rows[above], host),
                        columns_of(&rows[below], &session),
                    ];
                    let right = [
                        columns_of(&rows[above], "Alt <[]>"),
                        columns_of(&rows[below], layout),
                    ];
                    assert!(centered(&left[0], &left[1]), "{rows:?}");
                    assert!(centered(&right[0], &right[1]), "{rows:?}");
                    // The wider line of each pair reaches the edge, and the tiles start after it.
                    let names = left.iter().map(|line| line.end + 1).max().unwrap();
                    assert_eq!(left.iter().map(|line| line.start).min(), Some(1));
                    assert_eq!(bar.start(Target::Tab(0)), (0, names), "{rows:?}");
                    let status = bar.at(Target::NewTab).1.end;
                    assert!(
                        rows.iter().all(|row| row.chars().count() == 139),
                        "{rows:?}"
                    );
                    for (index, row) in rows.iter().enumerate() {
                        if index != above && index != below {
                            let row: Vec<_> = row.chars().collect();
                            let ends = row[..names].iter().chain(&row[status..]);
                            assert!(ends.into_iter().all(|cell| *cell == ' '), "{rows:?}");
                        }
                    }
                }
            }
        }
    }
}

/// A native window moves the lines beside the tabs to the middle, but not a button among them.
#[test]
fn cutout_rows_show_the_swap_layout_in_its_colors_without_a_button_mark() {
    for arrow_fonts in [false, true] {
        for (dirty, dimmed) in [(false, false), (true, false), (false, true)] {
            let mut info = tall_cutout(60, 77, 3);
            info.capabilities.arrow_fonts = arrow_fonts;
            info.session_dimmed = Some(dimmed);
            let colors = &mut info.style.colors;
            colors.text_unselected.background = PaletteColor::EightBit(1);
            colors.ribbon_unselected.background = PaletteColor::EightBit(2);
            colors.ribbon_selected.background = PaletteColor::EightBit(3);
            let mut bar = bar_with_ends("zeus", "session", "base", &info);
            let mut active = tab(0, "main", true);
            active.active_swap_layout_name = Some("base".into());
            active.is_swap_layout_dirty = dirty;
            bar.tabs(&[active, tab(1, "other", false)]);
            let frame = bar.raw(3, 140);
            let row = frame.split("\r\n").nth(1).unwrap();
            assert!(faces(row).iter().all(|(_, face)| !face.contains("BASE")));
            let cells = bar.cells(3, 140);
            let name = columns_of(&text(&cells[1]), " BASE ");
            let face = if dirty || dimmed { "48;5;2" } else { "48;5;3" };
            assert!(cells[1][name].iter().all(|cell| cell.1.contains(face)));
        }
    }
}

#[test]
fn cutout_rows_keep_a_line_without_a_second_one_in_the_middle() {
    let info = tall_cutout(60, 77, 3);
    let mut bar = bar_with_ends("zeus", "yinz", "base", &info);
    let stacked = bar.raw(3, 140);
    let mut without_name = info.clone();
    without_name.session_name = None;
    let mut hidden_name = info.clone();
    hidden_name.session_name = Some(SessionName::from("yinz"));
    hidden_name.style.hide_session_name = true;
    for info in [&without_name, &hidden_name] {
        bar.mode(info);
        let rows = bar.render(3, 140);
        columns_of(&rows[1], "zeus");
        assert!(!rows.concat().contains("yinz"), "{rows:?}");
        columns_of(&rows[0], "Alt <[]>");
        columns_of(&rows[1], "BASE");
    }
    let mut info = info.clone();
    info.session_name = Some(SessionName::from("yinz"));
    bar.mode(&info);
    assert_eq!(bar.raw(3, 140), stacked);

    // Hints and the scroll position have one line. The names keep theirs.
    let shows = |bar: &mut Bar, text: &str| {
        let rows = bar.render(3, 140);
        assert_eq!(columns_of(&rows[1], text).end, 139, "{rows:?}");
        assert!(!rows.concat().contains("Alt <[]>"), "{rows:?}");
        columns_of(&rows[0], "zeus");
        columns_of(&rows[1], "(yinz)");
    };
    bar.hint(8, "hint-one");
    shows(&mut bar, "hint-one");
    assert!(bar.timer());
    assert_eq!(bar.raw(3, 140), stacked);
    bar.event(Event::ActivePaneScroll(Some((2, 20))));
    shows(&mut bar, "[ SCROLL 2/20 ]");
    bar.event(Event::ActivePaneScroll(None));
    // So does a layout without keys.
    info.mode = InputMode::Locked;
    bar.mode(&info);
    let rows = bar.render(3, 140);
    columns_of(&rows[1], "BASE");
    assert!(!rows.concat().contains("Alt"), "{rows:?}");
}

#[test]
fn cutout_rows_give_up_the_session_name_before_the_active_name() {
    let (mut seen, mut whole) = (vec![], vec![]);
    for columns in 56..=130 {
        let gap = columns / 2 - 5;
        let info = tall_cutout(gap, gap + 10, 2);
        let mut bar = bar_with_ends("a-host", "a-session-name", "base", &info);
        bar.tabs(&[tab(0, "payments-worker", true), tab(1, "other", false)]);
        let rows = bar.render(2, columns);
        let host = rows[0].contains(" a-host ");
        let session = rows.concat().contains("session");
        if session {
            columns_of(&rows[1], "(a-session-name)");
            let title = title(&bar, &rows, 0).concat();
            assert!(title.chars().count() >= MIN_NAME_BUDGET, "{rows:?}");
        }
        if seen.last() != Some(&(host, session)) {
            seen.push((host, session));
            whole.push(shows_all(&bar, &rows, 2));
        }
    }
    // The host name is shortened at first.
    assert_eq!(seen, [(false, false), (true, false), (true, true)]);
    assert_eq!(whole, [true; 3]);
}

/// Whether a bar has this many tabs and no marker for a hidden tab or group.
fn shows_all(bar: &Bar, rows: &[String], tabs: usize) -> bool {
    (0..tabs).all(|index| bar.drawn(Target::Tab(index))) && !rows.concat().contains(['←', '→'])
}

/// Tabs with these names, the first of them active and with a swap layout.
fn named_tabs(names: &[&str], layout: &str) -> Vec<TabInfo> {
    let mut tabs: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(index, name)| grouped(tab(index, name, index == 0), 0, "work"))
        .collect();
    tabs[0].active_swap_layout_name = Some(layout.into());
    tabs
}

#[test]
fn cutout_names_and_swap_layout_stay_whatever_the_tabs() {
    for groups in [false, true] {
        for height in [1, 2, 3] {
            let info = tall_cutout(59, 81, height);
            let mut bar = bar_with_ends("fedora", "a-session-name", "vertical", &info);
            for count in 1..=30 {
                let mut tabs = named_tabs(&vec!["database"; count], "vertical");
                if groups {
                    tabs.push(grouped(tab(count, "elsewhere", false), 1, "play"));
                }
                bar.tabs(&tabs);
                let shown = bar.render(height.max(2), 150).concat();
                for text in ["fedora", "(a-session-name)", "Alt <[]>", "VERTICAL"] {
                    assert!(shown.contains(text), "{count} tabs, {height} rows: {shown}");
                }
            }
        }
    }
}

/// As the window gets narrower, each side gives up its own end, however many tabs there are.
#[test]
fn cutout_ends_give_way_only_to_a_narrow_window() {
    for height in [1, 2, 3] {
        let shown = |count: usize, columns: usize, left: usize| {
            let info = tall_cutout(left, left + 14, height);
            let mut bar = bar_with_ends("fedora", "a-session-name", "base", &info);
            bar.tabs(&named_tabs(&vec!["zsh"; count], "base"));
            let text = bar.render(height, columns).concat();
            ["(a-session-name)", " fedora ", "fe", "BASE"].map(|end| text.contains(end))
        };
        let (mut left_ends, mut right_ends) = (vec![], vec![]);
        for side in (24..=70).rev() {
            let left = shown(3, side + 14 + 80, side);
            let right = shown(3, 60 + 14 + side, 60);
            assert_eq!(left, shown(20, side + 14 + 80, side), "{side}");
            assert_eq!(right, shown(20, 60 + 14 + side, 60), "{side}");
            assert!(left[3] && right[0], "one side changes the other: {side}");
            if left_ends.last() != Some(&left) {
                left_ends.push(left);
            }
            if right_ends.last() != Some(&right) {
                right_ends.push(right);
            }
        }
        // First the session name goes, and then a part of the host name.
        assert_eq!(
            left_ends,
            [
                [true, true, true, true],
                [false, true, true, true],
                [false, false, true, true]
            ]
        );
        assert_eq!(
            right_ends,
            [[true, true, true, true], [true, true, true, false]]
        );
    }
}

/// One row needs more columns for the keys beside the layout than for anything else at that end.
#[test]
fn cutout_status_stays_without_room_for_the_keys() {
    let mut bar = bar_with_ends("zeus", "yinz", "vertical", &cutout(44, 56));
    let row = &bar.render(1, 100)[0];
    assert_eq!(columns_of(row, " VERTICAL ").end, 99, "{row}");
    assert!(!row.contains("Alt"), "{row}");
    let expected = bar.regions().to_vec();
    assert_eq!(bar.at(Target::NewTab).1.end, 99 - MIN_SLOT);
    let shows = |bar: &mut Bar, text: &str| {
        let row = &bar.render(1, 100)[0];
        assert_eq!(columns_of(row, text).end, 99, "{row}");
        assert_eq!(bar.regions(), expected, "{row}");
    };
    bar.hint(12, "a short hint");
    shows(&mut bar, "a short hint");
    assert!(bar.timer());
    let mut tabs = named_tabs(&["main", "other"], "base");
    bar.tabs(&tabs);
    bar.event(Event::ActivePaneScroll(Some((2, 20))));
    shows(&mut bar, "[ SCROLL 2/20 ]");
    tabs[0].active_swap_layout_name = None;
    bar.tabs(&tabs);
    shows(&mut bar, "[ SCROLL 2/20 ]");
}

/// Windows too narrow for fixed columns have no swap layout or hint in place of the button either.
#[test]
fn cutout_status_never_replaces_the_new_tab_button_in_a_narrow_window() {
    let mut shown = 0;
    for columns in 30..=60 {
        for height in [1, 2, 3] {
            let gap = columns / 2 - 6;
            let info = tall_cutout(gap, gap + 12, height);
            let mut bar = bar_with_ends("zeus", "yinz", "vertical", &info);
            let mut tabs = named_tabs(&["tests", "zsh", "server", "logs"], "vertical");
            let layout = tabs[0].active_swap_layout_name.take();
            bar.tabs(&tabs);
            bar.render(height, columns);
            let button = bar.drawn(Target::NewTab);
            tabs[0].active_swap_layout_name = layout;
            bar.tabs(&tabs);
            let rows = bar.render(height, columns);
            assert_eq!(bar.drawn(Target::NewTab), button, "{columns}: {rows:?}");
            shown += usize::from(button && rows.concat().contains("VERTICAL"));
            bar.hint(8, "hint-one");
            let rows = bar.render(height, columns);
            assert_eq!(bar.drawn(Target::NewTab), button, "{columns}: {rows:?}");
        }
    }
    assert!(shown > 0);
}

#[test]
fn cutout_rows_keep_the_host_name_when_the_session_name_does_not_fit() {
    for (height, groups) in [(1, false), (3, false), (2, true)] {
        let mut dropped = 0;
        for columns in 25..=60 {
            for gap in 4..columns / 2 {
                let mut info = tall_cutout(gap, gap + 14, height);
                let mut bar = bar_with_ends("zeus", "yinz", "base", &info);
                let tabs: Vec<_> = (0..4)
                    .map(|index| {
                        let group = if groups { index as u32 } else { 0 };
                        grouped(tab(index, "zsh", index == 0), group, "work")
                    })
                    .collect();
                bar.tabs(&tabs);
                let both = bar.render(height, columns).concat();
                info.session_name = Some(SessionName::from("yinz"));
                info.style.hide_session_name = true;
                bar.mode(&info);
                let alone = bar.render(height, columns).concat();
                assert!(
                    both.contains("zeus") || !alone.contains("zeus"),
                    "{height}, {columns}, {gap}: {both:?} {alone:?}"
                );
                dropped += usize::from(both.contains("zeus") && !both.contains("yinz"));
            }
        }
        assert!(dropped > 0);
    }
}

/// Two lines that do not fit beside the cutout would leave its left side empty.
#[test]
fn cutout_rows_drop_a_session_name_wider_than_the_left_side() {
    let session = "s".repeat(40);
    let mut bar = bar_with_ends("host", &session, "base", &tall_cutout(30, 47, 2));
    let rows = bar.render(2, 160);
    assert!(!rows.concat().contains("sss"), "{rows:?}");
    assert_eq!(columns_of(&rows[0], "host").start, 1);
    assert_eq!(bar.start(Target::Tab(0)), (0, 6));
    // Where the host name does not fit either, both go to the right.
    bar.mode(&ModeInfo {
        session_name: Some(SessionName::from("yinz")),
        ..tall_cutout(3, 20, 2)
    });
    let rows = bar.render(2, 160);
    assert_eq!(columns_of(&rows[0], "host").start, 22, "{rows:?}");
    assert_eq!(columns_of(&rows[1], "(yinz)").start, 21, "{rows:?}");
}

#[test]
fn cutout_rows_keep_the_breadcrumb_target_on_its_own_line() {
    for (hostname, height, groups) in [
        ("host", 2, false),
        ("host", 3, false),
        ("a-hostname-longer-than-the-breadcrumb", 3, false),
        ("host", 2, true),
        ("a-hostname-longer-than-the-breadcrumb", 2, true),
    ] {
        let mut bar = Bar::on(hostname);
        let mut info = nested(mode(false));
        info.top_cutout = tall_cutout(70, 87, height).top_cutout;
        bar.mode(&info);
        bar.tabs(&[
            grouped(tab(0, "main", true), 0, "work"),
            grouped(tab(1, "other", false), u32::from(groups), "play"),
        ]);
        let rows = bar.render(height, 160);
        // The names are together, also above the middle of three rows.
        let below = 1;
        let line = columns_of(&rows[below], "(parent ▸ child)");
        assert!(centered(&columns_of(&rows[0], hostname), &line), "{rows:?}");
        let ancestors = columns_of(&rows[below], "(parent ▸ ");
        assert_eq!(bar.at(Target::HostSession), (below, ancestors.clone()));
        let targets = bar.regions().iter();
        let targets = targets.filter(|region| region.target == Target::HostSession);
        assert_eq!(targets.count(), 1);
        let host = columns_of(&rows[0], &format!(" {hostname} "));
        assert_eq!(bar.host_name(), [(0, host.clone())]);
        for column in [ancestors.start, ancestors.end - 1] {
            bar.click((below, column), PluginCommand::FocusHostSession);
            if host.contains(&column) {
                bar.click((0, column), run(Action::OpenSessions));
            } else {
                bar.click_does_nothing((0, column));
            }
        }
        bar.click_does_nothing((below, ancestors.end));
    }
}

/// Two groups, the first of them with two tabs, and a swap layout.
fn grouped_tabs_with_layout() -> Vec<TabInfo> {
    let mut active = grouped(tab(0, "main", true), 0, "work");
    active.active_swap_layout_name = Some("base".into());
    vec![
        active,
        grouped(tab(1, "other", false), 0, "work"),
        grouped(tab(2, "third", false), 1, "play"),
    ]
}

#[test]
fn cutout_names_and_swap_layout_span_the_groups_and_the_tabs() {
    for height in [2, 3, 4] {
        let mut bar = bar_with_ends("zeus", "session", "base", &tall_cutout(60, 77, height));
        bar.tabs(&grouped_tabs_with_layout());
        let (above, below) = [(0, 1), (0, 1), (1, 2)][height - 2];
        let rows = bar.render(height, 140);
        let names = [
            columns_of(&rows[above], "zeus"),
            columns_of(&rows[below], "(session)"),
        ];
        let swap = [
            columns_of(&rows[above], "Alt <[]>"),
            columns_of(&rows[below], " BASE "),
        ];
        assert!(centered(&names[0], &names[1]), "{rows:?}");
        assert!(centered(&swap[0], &swap[1]), "{rows:?}");
        // Both rows start after the names and end before the swap layout.
        assert_eq!(bar.start(Target::Group(0)), (0, 11));
        assert_eq!(bar.start(Target::Tab(0)), (1, 11));
        let end = bar.at(Target::NewGroup).1.end;
        assert_eq!(bar.at(Target::NewTab).1.end, end);
        assert_eq!(end, 139 - MIN_SLOT);
        bar.click(bar.start(Target::NewGroup), run(Action::NewTabGroup));
        bar.click(bar.start(Target::NewTab), NEW_TAB);
        bar.click(bar.start(Target::Tab(1)), switch(2));
        bar.click(
            bar.start(Target::Group(1)),
            run(Action::SwitchTabGroup { id: 1 }),
        );
        for row in 0..height {
            bar.click_does_nothing((row, 10));
            bar.click_does_nothing((row, end));
        }

        // A hint is in the middle, which is beside the groups if there are two rows. The tabs do not
        // move.
        let tabs = tab_regions(&bar);
        bar.hint(8, "hint-one");
        let hinted = bar.render(height, 140);
        assert_eq!(columns_of(&hinted[(height - 1) / 2], "hint-one").end, 139);
        assert!(!hinted.concat().contains("Alt"), "{hinted:?}");
        assert!(!hinted.concat().contains("BASE"), "{hinted:?}");
        columns_of(&hinted[below], "(session)");
        assert_eq!(tab_regions(&bar), tabs);
        assert!(bar.timer());
        assert_eq!(bar.render(height, 140), rows);
        // One that is too wide leaves the swap layout there.
        bar.hint(130, &"h".repeat(130));
        assert_eq!(bar.render(height, 140), rows);
    }
}

/// Where the tabs and their plus button are.
fn tab_regions(bar: &Bar) -> Vec<(Target, usize, Range<usize>)> {
    let regions = bar.regions().iter();
    regions
        .filter(|region| matches!(region.target, Target::Tab(_) | Target::NewTab))
        .map(|region| (region.target, region.row, region.columns.clone()))
        .collect()
}

#[test]
fn cutout_status_beside_the_groups_does_not_move_the_tabs() {
    let bindings = |base_only: bool| {
        let mut keybinds = swap_keybinds();
        let mut tmux = keybinds[0].1.clone();
        let space = "Space".parse::<KeyWithModifier>().unwrap();
        tmux.push((space, vec![Action::NextSwapLayout]));
        keybinds.push((InputMode::Tmux, tmux));
        if base_only {
            // Only the base mode has keys.
            keybinds[0].0 = InputMode::Locked;
        }
        keybinds
    };
    let names = ["zsh", "api server", "a longer tab title", "logs", "vim"];
    // How often the layout was on two lines, and each status was shown instead.
    let (mut reserved, mut shown) = (0, [0; 4]);
    for columns in (60..=220).step_by(4) {
        for height in [2, 3, 5] {
            for (session, base) in [
                ("main", InputMode::Normal),
                ("main", InputMode::Locked),
                ("", InputMode::Normal),
            ] {
                let gap = columns / 2 - 8;
                let mut info = tall_cutout(gap, gap + 16, height);
                info.keybinds = bindings(base == InputMode::Locked);
                info.session_name = Some(SessionName::from("main"));
                info.style.hide_session_name = session.is_empty();
                info.base_mode = Some(base);
                info.mode = base;
                let mut bar = Bar::on("fedora");
                bar.mode(&info);
                let mut tabs = named_tabs(&names, "base");
                for (index, group) in ["play", "a long group name"].iter().enumerate() {
                    let tab = tab(tabs.len(), "elsewhere", false);
                    tabs.push(grouped(tab, index as u32 + 1, group));
                }
                bar.tabs(&tabs);
                let rows = bar.render(height, columns);
                let expected = tab_regions(&bar);
                let two_lines = rows[1..].concat().contains("BASE");
                reserved += usize::from(two_lines);
                let mut check = |bar: &mut Bar, index: usize, text: &str| {
                    let changed = bar.render(height, columns);
                    let context = format!("{columns}, {height}, {text}: {rows:?} {changed:?}");
                    assert_eq!(tab_regions(bar), expected, "{context}");
                    // The names and the tabs keep their text too.
                    let end = expected.iter().map(|(.., columns)| columns.end).max();
                    for (row, before) in changed[1..].iter().zip(&rows[1..]) {
                        let start = |row: &str| row.chars().take(end.unwrap()).collect::<String>();
                        assert_eq!(start(row), start(before), "{context}");
                    }
                    shown[index] += usize::from(two_lines && changed[0].contains(text));
                };
                bar.hint(12, &"h".repeat(12));
                check(&mut bar, 0, "hhh");
                assert!(bar.timer());
                for scroll in [(0, 1), (12345, 67890)] {
                    bar.event(Event::ActivePaneScroll(Some(scroll)));
                    check(&mut bar, 1, "SCROLL");
                }
                bar.event(Event::ActivePaneScroll(None));
                // One of these has no keys, and the other wider ones.
                info.mode = match base {
                    InputMode::Locked => InputMode::Normal,
                    _ => InputMode::Locked,
                };
                bar.mode(&info);
                check(&mut bar, 2, "BASE");
                info.mode = InputMode::Tmux;
                bar.mode(&info);
                check(&mut bar, 3, "BASE");
                info.mode = base;
                bar.mode(&info);
                assert_eq!(bar.render(height, columns), rows);
            }
        }
    }
    assert!(
        reserved > 0 && shown.iter().all(|count| *count > 0),
        "{reserved} {shown:?}"
    );
}

#[test]
fn cutout_hint_beside_the_groups_leaves_the_names_in_their_rows() {
    let tabs: Vec<_> = ["frontend-1", "backend-main", "a-long-group-name-"]
        .iter()
        .enumerate()
        .map(|(index, name)| grouped(tab(index, "main", index == 1), index as u32, name))
        .map(|tab| TabInfo {
            active_swap_layout_name: Some("vertical".into()),
            ..tab
        })
        .collect();
    let (mut stacked, mut shown) = (0, 0);
    for columns in 90..=130 {
        for height in [2, 5] {
            let gap = columns * 3 / 5 - 7;
            let info = tall_cutout(gap, gap + 14, height);
            let mut bar = bar_with_ends("a-long-hostname", "yinz", "base", &info);
            bar.tabs(&tabs);
            let names = |rows: &[String]| {
                ["a-long-hostname", "(yinz)"]
                    .map(|name| rows.iter().position(|row| row.contains(name)))
            };
            let rows = bar.render(height, columns);
            bar.hint(12, &"h".repeat(12));
            let hinted = bar.render(height, columns);
            shown += usize::from(hinted[0].contains("hhh"));
            assert_eq!(names(&hinted), names(&rows), "{rows:?} {hinted:?}");
            stacked += usize::from(rows[1..].concat().contains("(yinz)"));
        }
    }
    assert!(stacked > 0 && shown > 0);
}

#[test]
fn cutout_names_and_swap_layout_fall_back_to_the_group_row() {
    for height in [2, 3] {
        // Whether the names and the swap layout were on two lines.
        let mut seen = vec![];
        for columns in 20..=140 {
            let gap = columns / 2 - 6;
            let info = tall_cutout(gap, gap + 12, height);
            let mut bar = bar_with_ends("zeus", "session", "base", &info);
            bar.tabs(&grouped_tabs_with_layout());
            let rows = bar.render(height, columns);
            let below = rows[1..].concat();
            let names = below.contains("(session)");
            let swap = rows[0].contains("Alt <[]>");
            assert!(names || !swap, "{columns}: {rows:?}");
            assert_eq!(below.contains("BASE"), swap, "{columns}: {rows:?}");
            assert!(!below.contains("Alt"));
            // Alone, the host name is in the middle. The layout for narrow windows, which have no
            // room for ends of a fixed width, has it beside the groups.
            let side = MIN_TAB_WIDTH + room(&marker_label(usize::MAX, true));
            let fixed = gap >= side && columns > gap + 12 + side + " + ".len();
            let alone = usize::from(height == 3 && !names && fixed);
            let hosts = (0..height).filter(|row| rows[*row].contains("zeus"));
            assert!(hosts.into_iter().all(|row| row == alone), "{rows:?}");
            assert!(bar.drawn(Target::Tab(0)) && bar.drawn(Target::Group(0)));
            // Nothing is drawn over the shared ends.
            for region in bar.regions() {
                let row: Vec<_> = rows[region.row].chars().collect();
                let shown: String = row[region.columns.clone()].iter().collect();
                if region.target == Target::HostName {
                    // Alone, it takes the pointer in every row.
                    let blank = alone > 0 && region.row != alone;
                    let named = [" zeus ", " ze… ", " z… "].contains(&&*shown);
                    let expected = if blank {
                        shown.trim().is_empty()
                    } else {
                        named
                    };
                    assert!(expected, "{rows:?}");
                    continue;
                }
                for text in ["zeus", "session", "Alt", "BASE"] {
                    assert!(!shown.contains(text), "{columns}: {rows:?}");
                }
            }
            if seen.last() != Some(&(names, swap)) {
                seen.push((names, swap));
            }
        }
        // The names have two lines first as the bar gets wider.
        assert_eq!(seen, [(false, false), (true, false), (true, true)]);
    }
}

#[test]
fn cutout_swap_layout_gives_way_before_the_host_name_is_shortened() {
    for height in [2, 3] {
        let mut spans = false;
        for columns in 40..=140 {
            let gap = columns / 3;
            let mut info = tall_cutout(gap, gap + 19, height);
            info.style.hide_session_name = true;
            let mut bar = bar_with_ends("a-long-hostname", "yinz", "base", &info);
            let mut tabs = grouped_tabs_with_layout();
            bar.tabs(&tabs);
            let with_layout = bar.render(height, columns);
            tabs[0].active_swap_layout_name = None;
            bar.tabs(&tabs);
            let without = bar.render(height, columns);
            let whole = |rows: &[String]| rows[0].contains(" a-long-hostname ");
            assert!(
                whole(&with_layout) || !whole(&without),
                "{columns}: {with_layout:?} {without:?}"
            );
            spans |= with_layout[1..].concat().contains("BASE");
        }
        assert!(spans);
    }
}

#[test]
fn wrapped_names_break_between_words_and_keep_their_flags() {
    use Shown::{OneLine, Short, Split, Wrapped};
    /// A name, its flags, the budget, the rows, and what they should give.
    type Case<'a> = (&'a str, &'a str, usize, usize, &'a [&'a str], Shown);
    let cases: [Case; 13] = [
        ("one line", " [!]", 12, 3, &["one line [!]"], OneLine),
        ("two words", "", 8, 2, &["two", "words"], Wrapped),
        (
            "notch-mode-layout",
            "",
            12,
            2,
            &["notch-mode-", "layout"],
            Wrapped,
        ),
        // A line is no wider than it has to be, whatever the budget.
        (
            "aaaa bbbb cccc",
            "",
            13,
            3,
            &["aaaa", "bbbb", "cccc"],
            Wrapped,
        ),
        // A word is split only if nothing else holds the whole name.
        ("abcdefghij", "", 8, 2, &["abcde", "fghij"], Wrapped),
        (
            "two words",
            " (SYNC)",
            9,
            2,
            &["two words", "(SYNC)"],
            Wrapped,
        ),
        (
            "two words",
            " (SYNC)",
            13,
            2,
            &["two words", "(SYNC)"],
            Wrapped,
        ),
        ("界界界界", "", 5, 2, &["界界", "界界"], Wrapped),
        // Splitting a shorter word is still better than losing the end of the name.
        (
            "fix implementation",
            "",
            9,
            2,
            &["fix imple", "mentation"],
            Split,
        ),
        (
            "fix implementation",
            "",
            14,
            2,
            &["fix", "implementation"],
            Wrapped,
        ),
        (
            "far too many words here",
            "",
            8,
            2,
            &["far too", "many wo…"],
            Short,
        ),
        (
            "far too many words",
            " [!]",
            8,
            2,
            &["far too", "man… [!]"],
            Short,
        ),
        ("too long", "", 5, 1, &["too …"], Short),
    ];
    for (name, flags, budget, height, lines, shown) in cases {
        let lines: Vec<_> = lines.iter().map(|line| String::from(*line)).collect();
        assert_eq!(
            wrap(
                &TabTitle::of(name.into()),
                flags,
                budget,
                height,
                SHORTEST_NAME
            ),
            (lines, shown),
            "{name}{flags}"
        );
    }
    // Every line fits, and a wrapped name loses nothing but blanks at its breaks.
    let squeeze = |text: &str| text.replace(' ', "");
    for name in [
        "a bb ccc dddd eeeee",
        "x/y.z:w_v-u",
        "界 a界b 界界界",
        "  padded  name  ",
    ] {
        for (budget, height) in
            (1..24).flat_map(|budget| (1..5).map(move |height| (budget, height)))
        {
            let title = TabTitle::of(name.into());
            let (lines, shown) = wrap(&title, "", budget, height, SHORTEST_NAME);
            assert!(lines.len() <= height);
            for line in &lines {
                assert!(
                    room(line) <= budget.max(SHORTEST_NAME),
                    "{lines:?} in {budget}"
                );
            }
            if shown != Short {
                assert_eq!(squeeze(&lines.concat()), squeeze(name));
            }
        }
    }
}

/// A title that is too long leaves no columns blank but those of a wide character or a break.
#[test]
fn shortened_titles_fill_every_line() {
    let long = "yinz:tall-tabs-text fixes the titles of tabs in a bar with several rows".repeat(4);
    for flags in ["", " [!]", " (FULLSCREEN) [!]"] {
        for (budget, height) in (18..60).flat_map(|budget| (2..5).map(move |rows| (budget, rows))) {
            let title = TabTitle::of(long.clone());
            let (lines, shown) = wrap(&title, flags, budget, height, SHORTEST_NAME);
            let used: usize = lines.iter().map(|line| room(line)).sum();
            assert_eq!((lines.len(), shown), (height, Shown::Short));
            assert!(lines.iter().all(|line| room(line) <= budget), "{lines:?}");
            assert!(used + height > budget * height, "{budget}: {lines:?}");
            assert!(lines.concat().ends_with(&format!("…{flags}")), "{lines:?}");
        }
    }
}

#[test]
fn shortened_titles_keep_what_stands_around_the_name() {
    let title = TabTitle {
        before: "[5] ".into(),
        names: ["yinz:main", "tall-tabs-text", "notch"]
            .map(Into::into)
            .into(),
        after: " #1 [ EXITED ]".into(),
        after_short: " #1 [ EXITED ]".into(),
    };
    let whole = "[5] yinz:main + tall-tabs-text + notch #1 [ EXITED ]";
    for (columns, expected) in [
        (52, whole),
        (51, "[5] yinz:main + tall-tabs-text + not… #1 [ EXITED ]"),
        (49, "[5] yinz:main + tall-tabs-text +1 #1 [ EXITED ]"),
        (40, "[5] yinz:main + tall-t… +1 #1 [ EXITED ]"),
        (30, "[5] yinz:main +2 #1 [ EXITED ]"),
        (20, "[5] yinz:main + tal…"),
    ] {
        assert_eq!(shorten(&title, columns), expected, "{columns}");
    }
}

/// Titles that differ only at the end look alike once a bar shortens them, so they show the numbers
/// that their names have.
#[test]
fn shortened_titles_that_look_alike_are_numbered() {
    let mut tabs: Vec<_> = (0..5).map(|index| tab(index, "zsh", index == 2)).collect();
    for (index, last) in ["topic-one", "topic-two"].into_iter().enumerate() {
        let number = format!(" #{}", index + 1);
        tabs[index].name = format!("yinz:agent-session-archive-browser +2{number}");
        tabs[index].title = Some(TabTitle {
            names: ["yinz:agent-session-archive-browser", "main", last]
                .map(Into::into)
                .into(),
            after_short: number,
            ..TabTitle::default()
        });
    }
    let mut bar = Bar::new();
    bar.tabs(&tabs);
    for (info, columns, ends) in [
        (tall(2), 140, ["#1", "#2"]),
        (tall_cutout(80, 100, 2), 170, ["#1", "#2"]),
        // Whole titles do without.
        (tall(2), 200, ["one", "two"]),
    ] {
        bar.mode(&info);
        let rows = bar.render(2, columns);
        for (index, end) in ends.into_iter().enumerate() {
            let shown = title(&bar, &rows, index).concat();
            assert!(shown.ends_with(end), "{columns}: {rows:?}");
        }
    }
}

/// The host cuts a tab's name for the bars with a single row, and counts the projects that it leaves
/// out. Beside a notch and in tall tabs, the whole title shows if it fits.
#[test]
fn cutout_tabs_show_the_whole_title_that_the_name_is_cut_from() {
    let mut shared = tab(0, "yinz:agent-session-archive-browser +2", true);
    shared.title = Some(TabTitle {
        names: [
            "yinz:agent-session-archive-browser",
            "main",
            "tall-tabs-text",
        ]
        .map(Into::into)
        .into(),
        ..TabTitle::default()
    });
    // A break drops the blank there.
    let squeeze = |text: &str| text.replace(' ', "");
    let whole = squeeze(&shared.title.as_ref().unwrap().whole());
    let tabs = [shared.clone(), tab(1, "zsh", false)];
    let mut bar = Bar::new();
    bar.tabs(&tabs);
    for info in [tall_cutout(60, 76, 2), tall(2), tall(1)] {
        bar.mode(&info);
        let rows = bar.render(info.top_cutout.unwrap().rows, 170);
        let shown = title(&bar, &rows, 0);
        assert_eq!(squeeze(&shown.concat()), whole, "{rows:?}");
    }
    // With less room, only what does not fit is left out.
    bar.mode(&tall(2));
    let rows = bar.render(2, 80);
    let shown = title(&bar, &rows, 0).concat();
    assert!(
        shown.contains("browser") && shown.contains("main"),
        "{rows:?}"
    );
    // A plain row keeps to the name.
    bar.mode(&mode(false));
    let row = bar.render(1, 170).remove(0);
    assert!(row.contains(&shared.name) && !row.contains("main"), "{row}");
}

/// Beside a cutout that leaves no room for fixed ends, long titles hide no tabs that the names cut
/// from them would show. They only take the columns that are left.
#[test]
fn cutout_tabs_with_long_titles_hide_no_other_tabs() {
    let names = [
        "yinz:agent-session-archive-browser",
        "main",
        "tall-tabs-text",
    ]
    .map(Into::into);
    let title = TabTitle {
        names: names.into(),
        ..TabTitle::default()
    };
    let shown = |bar: &Bar| {
        let tabs = (0..5).filter(|tab| {
            let target = Target::Tab(*tab);
            bar.regions().iter().any(|region| region.target == target)
        });
        tabs.count()
    };
    for (height, columns) in (1..=3).flat_map(|rows| [94, 139, 184].map(|cols| (rows, cols))) {
        let [names, titles] = [None, Some(title.clone())].map(|title| {
            let tabs: Vec<_> = (0..5)
                .map(|index| TabInfo {
                    title: title.clone(),
                    ..tab(index, "yinz:agent-session-archive-browser +2", index == 0)
                })
                .collect();
            let mut bar = Bar::new();
            bar.tabs(&tabs);
            bar.mode(&tall_cutout(15, 40, height));
            bar.render(height, columns);
            shown(&bar)
        });
        assert_eq!(titles, names, "{height} rows of {columns} columns");
    }
    let mut lone = tab(0, "yinz:agent-session-archive-browser +2", true);
    lone.title = Some(title.clone());
    let mut bar = Bar::new();
    bar.tabs(&[lone]);
    bar.mode(&tall_cutout(15, 40, 2));
    let rows = bar.render(2, 94);
    let squeeze = |text: &str| text.replace(' ', "");
    let lines = self::title(&bar, &rows, 0).concat();
    assert_eq!(squeeze(&lines), squeeze(&title.whole()), "{rows:?}");
}

/// The slots of other clients take columns beside a title as they do beside the name that is cut from
/// it, so a long title hides no tabs in a shared session either.
#[test]
fn cutout_tabs_with_long_titles_and_other_clients_hide_no_other_tabs() {
    let title = |names: [&str; 3]| TabTitle {
        names: names.map(Into::into).into(),
        ..TabTitle::default()
    };
    let long = (
        "yinz:agent-session-archive-browser +2",
        title([
            "yinz:agent-session-archive-browser",
            "main",
            "tall-tabs-text",
        ]),
    );
    // The name is narrower than any budget of the title.
    let short = (
        "yinz +2",
        title(["yinz", "agent-session-archive-browser-with-more", "docs"]),
    );
    let everywhere: &[usize] = &[0, 1, 2, 3, 4];
    // In each of these, slots beside a title as wide as the whole tile would hide a tab.
    let cases = [
        (&long, 3, everywhere, 1, 3, [88].as_slice()),
        (&long, 5, everywhere, 1, 3, &[88, 106, 126]),
        (&long, 5, &[0], 3, 2, &[96, 118, 138]),
        (&long, 5, &[1], 1, 3, &[86, 104, 122]),
        (&long, 5, &[1], 3, 2, &[96, 118, 138]),
        (&short, 3, everywhere, 3, 2, &[80, 87]),
        (&short, 5, everywhere, 1, 3, &[90, 109]),
        (&short, 5, everywhere, 3, 2, &[100, 125]),
        (&short, 5, &[0], 3, 2, &[86, 97]),
        (&short, 5, &[1], 1, 3, &[93]),
        (&short, 5, &[1], 3, 2, &[96, 98]),
    ];
    for ((name, title), count, shared, clients, height, widths) in cases {
        for &columns in widths {
            let [names, titles] = [None, Some(title.clone())].map(|title| {
                let tabs: Vec<_> = (0..count)
                    .map(|index| TabInfo {
                        title: title.clone(),
                        other_focused_clients: (1..=clients)
                            .filter(|_| shared.contains(&index))
                            .map(ClientId::new)
                            .collect(),
                        ..tab(index, name, index == 0)
                    })
                    .collect();
                let mut bar = Bar::new();
                bar.tabs(&tabs);
                bar.mode(&tall_cutout(15, 40, height));
                bar.render(height, columns);
                let regions = bar.regions();
                (0..count)
                    .filter(|tab| {
                        let target = Target::Tab(*tab);
                        regions.iter().any(|region| region.target == target)
                    })
                    .count()
            });
            assert!(
                titles >= names,
                "{name}: {height} rows of {columns} columns, {clients} clients on {shared:?} of {count}: \
                 {titles} tabs with titles, {names} with names"
            );
        }
    }
}

/// Its whole label opens the list in one row, also when it is shortened. The names beside it and the
/// SSH mark after it do not.
#[test]
fn tab_bar_host_name_opens_the_session_list() {
    let mut named = mode(false);
    named.session_name = Some(SessionName::from("yinz"));
    for over_ssh in [false, true] {
        for (info, session, breadcrumb) in [
            (mode(false), "", ""),
            (named.clone(), "(yinz) ", ""),
            (nested(mode(false)), "(parent ▸ child) ", "(parent ▸ "),
        ] {
            let mut bar = Bar::on("zeus");
            bar.mode(&ModeInfo {
                over_ssh: Some(over_ssh),
                ..info
            });
            bar.tabs(&[tab(0, "main", true)]);
            let row = bar.render(1, 120).remove(0);
            let names = format!(" zeus {}", if over_ssh { SSH_ICON } else { "" });
            assert!(row.starts_with(&format!("{names}{session}")), "{row}");
            assert_eq!(bar.host_name(), [(0, 0..6)]);
            let names = names.chars().count();
            let ancestors = names..names + breadcrumb.chars().count();
            assert_eq!(bar.start(Target::Tab(0)).1, names + width(session));
            for column in 0..bar.start(Target::Tab(0)).1 {
                match column {
                    0..6 => bar.click((0, column), run(Action::OpenSessions)),
                    _ if ancestors.contains(&column) => {
                        bar.click((0, column), PluginCommand::FocusHostSession);
                    },
                    _ => bar.click_does_nothing((0, column)),
                }
            }
        }
    }

    let host = "workstation";
    let mut bar = Bar::on(host);
    bar.mode(&mode(false));
    bar.tabs(&[tab(0, "main", true)]);
    let (mut whole, mut shortened, mut gone) = (0, 0, 0);
    for columns in 1..40 {
        let row = bar.render(1, columns).remove(0);
        let label = (2..=host.len())
            .rev()
            .map(|budget| format!(" {} ", ellipsize(host, budget)))
            .find(|label| row.starts_with(label));
        let end = label.as_ref().map_or(0, |label| label.chars().count());
        match &label {
            Some(label) if label.contains('…') => shortened += 1,
            Some(_) => whole += 1,
            None => gone += 1,
        }
        let expected: Vec<_> = label.iter().map(|_| (0, 0..end)).collect();
        assert_eq!(bar.host_name(), expected, "{columns}: {row}");
        for column in 0..end {
            bar.click((0, column), run(Action::OpenSessions));
        }
        // The active tab is next to it.
        bar.click_does_nothing((0, end));
    }
    assert!(whole > 0 && shortened > 0 && gone > 0);
}

/// Above the session name, the host name's target is on its own line. Alone in its strip, it takes
/// every row of it, and with groups that strip has one row.
#[test]
fn cutout_host_name_opens_the_session_list_in_its_own_rows() {
    let mut named = mode(false);
    named.session_name = Some(SessionName::from("a-session"));
    let mut hidden = named.clone();
    hidden.style.hide_session_name = true;
    for height in 1..=5 {
        for groups in [false, true] {
            for (info, session) in [
                (&mode(false), ""),
                (&hidden, ""),
                (&named, "(a-session)"),
                (&nested(mode(false)), "(parent ▸ child)"),
            ] {
                for (over_ssh, gap) in [false, true].into_iter().flat_map(|over_ssh| {
                    [tall_cutout(60, 77, height), tall(height)].map(|mode| (over_ssh, mode))
                }) {
                    let mut bar = Bar::on("zeus");
                    bar.mode(&ModeInfo {
                        over_ssh: Some(over_ssh),
                        top_cutout: gap.top_cutout,
                        ..info.clone()
                    });
                    bar.tabs(&[
                        grouped(tab(0, "main", true), 0, "work"),
                        grouped(tab(1, "other", false), u32::from(groups), "play"),
                    ]);
                    let rows = height.max(if groups { 2 } else { 1 });
                    let drawn = bar.render(rows, 140);
                    let case = format!(
                        "{:?}, groups {groups}, {session:?}, {over_ssh}: {drawn:?}",
                        gap.top_cutout
                    );
                    let line = drawn.iter().position(|row| row.contains(" zeus "));
                    let line = line.unwrap_or_else(|| panic!("{case}"));
                    let label = columns_of(&drawn[line], " zeus ");
                    let expected: Vec<_> = if (groups && height < 3) || !session.is_empty() {
                        vec![line]
                    } else {
                        assert_eq!(line, (height - 1) / 2, "{case}");
                        (0..height).collect()
                    };
                    let expected: Vec<_> =
                        expected.iter().map(|row| (*row, label.clone())).collect();
                    assert_eq!(bar.host_name(), expected, "{case}");
                    assert_eq!(
                        drawn.concat().contains(&format!(" zeus {SSH_ICON}")),
                        over_ssh,
                        "{case}"
                    );
                    assert!(drawn.concat().contains(session), "{case}");
                    let breadcrumb = bar
                        .drawn(Target::HostSession)
                        .then(|| bar.at(Target::HostSession));
                    assert_eq!(breadcrumb.is_some(), session.contains('▸'), "{case}");
                    let regions = bar.regions().to_vec();
                    for (row, column) in (0..rows).flat_map(|row| (0..60).map(move |at| (row, at)))
                    {
                        let hit = regions
                            .iter()
                            .find(|region| region.row == row && region.columns.contains(&column));
                        match hit.map(|region| region.target) {
                            Some(Target::HostName) => {
                                bar.click((row, column), run(Action::OpenSessions));
                            },
                            Some(Target::HostSession) => {
                                bar.click((row, column), PluginCommand::FocusHostSession);
                            },
                            Some(_) => {},
                            None => bar.click_does_nothing((row, column)),
                        }
                    }
                }
            }
        }
    }
}

/// A shortened host name is laid out before the session name is considered, and its target still takes
/// every row.
#[test]
fn cutout_shortened_host_name_opens_the_session_list_in_every_row() {
    for height in 1..=3 {
        for over_ssh in [false, true] {
            let mut bar = Bar::on(&"h".repeat(40));
            bar.mode(&ModeInfo {
                over_ssh: Some(over_ssh),
                ..tall_cutout(20, 40, height)
            });
            bar.tabs(&[tab(0, "main", true)]);
            let drawn = bar.render(height, 60);
            // A tab that can wrap leaves more room for the name.
            let end = if height == 1 { 15 } else { 16 };
            let label = format!(" {}… ", "h".repeat(end - 3));
            assert!(drawn[(height - 1) / 2].starts_with(&label), "{drawn:?}");
            let rows: Vec<_> = (0..height).map(|row| (row, 0..end)).collect();
            assert_eq!(bar.host_name(), rows);
            for row in 0..height {
                for column in 0..end {
                    bar.click((row, column), run(Action::OpenSessions));
                }
                bar.click_does_nothing((row, end));
            }
        }
    }
}

/// The part of a cell's style that sets its background.
fn background_of((_, style): &Cell) -> &str {
    style.split_once("48;").map_or("", |(_, color)| color)
}

/// Under the pointer the label looks like a tab there, over all of its rows. Nothing moves, and the
/// SSH mark and the session name stay as they are.
#[test]
fn tab_bar_host_name_highlights_like_a_tab() {
    let themed = |arrow_fonts, dimmed| {
        let mut info = mode(arrow_fonts);
        info.session_dimmed = Some(dimmed);
        let colors = &mut info.style.colors;
        for (index, color) in [
            &mut colors.text_unselected.base,
            &mut colors.text_unselected.background,
            &mut colors.ribbon_unselected.base,
            &mut colors.ribbon_unselected.background,
            &mut colors.ribbon_unselected.emphasis_1,
        ]
        .into_iter()
        .enumerate()
        {
            *color = PaletteColor::EightBit(index as u8 + 1);
        }
        info
    };
    let hovered_tab = {
        let mut bar = Bar::new();
        bar.mode(&themed(false, false));
        bar.tabs(&[tab(0, "main", true), tab(1, "other", false)]);
        bar.raw(1, 80);
        let (row, columns) = bar.at(Target::Tab(1));
        assert!(bar.hover((row, columns.start)));
        // After its arrow and a blank.
        bar.cells(1, 80)[row][columns.start + 2].clone()
    };
    assert_eq!(hovered_tab.0, 'o');

    let long = "h".repeat(40);
    let wide = |height| (140, Some((60, 77, height)), height);
    let narrow = |height| (60, Some((20, 40, height)), height);
    let tall = |height| (140, Some((0, 0, height)), height);
    for (host, session, (columns, gap, rows), highlighted) in [
        ("zeus", None, (140, None, 1), 1),
        ("zeus", Some("yinz"), (140, None, 1), 1),
        ("zeus", None, wide(1), 1),
        ("zeus", None, wide(2), 2),
        ("zeus", None, wide(3), 3),
        ("zeus", Some("a-session"), wide(2), 1),
        ("zeus", Some("a-session"), wide(3), 1),
        ("zeus", None, tall(1), 1),
        ("zeus", None, tall(3), 3),
        ("zeus", Some("a-session"), tall(3), 1),
        (&long, None, narrow(2), 2),
        (&long, None, narrow(3), 3),
        (&long, Some("yinz"), narrow(3), 3),
    ] {
        for (over_ssh, arrow_fonts, dimmed) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (false, false, true),
            (true, false, true),
        ] {
            let mut info = themed(arrow_fonts, dimmed);
            info.over_ssh = Some(over_ssh);
            info.session_name = session.map(SessionName::from);
            info.top_cutout = gap.map(|(start, end, rows)| CutoutColumns { start, end, rows });
            let mut bar = Bar::on(host);
            bar.mode(&info);
            bar.tabs(&[tab(0, "main", true)]);
            let raw = bar.raw(rows, columns);
            let plain = bar.cells(rows, columns);
            let regions = bar.regions().to_vec();
            let label = bar.host_name();
            let case = format!("{info:?}: {:?}", bar.render(rows, columns));
            assert_eq!(label.len(), highlighted, "{case}");
            let marked = raw.contains(crate::connection::MARK);
            assert_eq!(marked, over_ssh && host == "zeus", "{case}");
            for (row, at) in &label {
                for column in [at.start, at.end - 1] {
                    assert_eq!(bar.hover((*row, column)), !arrow_fonts, "{case}");
                    let hovered = bar.cells(rows, columns);
                    assert_eq!(bar.regions(), regions, "{case}");
                    if arrow_fonts || dimmed {
                        assert_eq!(bar.raw(rows, columns), raw, "{case}");
                    }
                    for (row, (cells, plain)) in hovered.iter().zip(&plain).enumerate() {
                        assert_eq!(text(cells), text(plain), "{case}");
                        for (column, (cell, plain)) in cells.iter().zip(plain).enumerate() {
                            let target = Region {
                                row,
                                columns: at.clone(),
                                target: Target::HostName,
                            };
                            let inside = regions.contains(&target) && at.contains(&column);
                            if !inside || arrow_fonts || dimmed {
                                assert_eq!(cell, plain, "{row}, {column}: {case}");
                                continue;
                            }
                            let expected = background_of(&hovered_tab);
                            assert_eq!(background_of(cell), expected, "{case}");
                            assert_ne!(background_of(plain), expected, "{case}");
                            if cell.0 != ' ' {
                                assert_eq!(cell.1, hovered_tab.1, "{case}");
                            }
                        }
                    }
                    // Nothing is highlighted next to it, where the mark can be with its tooltip.
                    assert_eq!(bar.hover((*row, at.end)), !arrow_fonts, "{case}");
                    let beside = bar.raw(rows, columns);
                    let tooltip = beside
                        .strip_prefix(&raw)
                        .unwrap_or_else(|| panic!("{case}"));
                    assert_eq!(tooltip.is_empty(), !marked, "{case}");
                }
            }
        }
    }
}

#[test]
fn tab_bar_host_name_loses_its_highlight_when_it_moves() {
    let mut bar = Bar::on("zeus");
    let mut info = tall_cutout(60, 77, 3);
    info.capabilities.arrow_fonts = false;
    bar.mode(&info);
    bar.tabs(&[tab(0, "main", true)]);
    let plain = bar.raw(3, 140);
    let (row, columns) = bar.host_name().remove(0);
    assert!(bar.hover((row, columns.start)));
    assert_ne!(bar.raw(3, 140), plain);
    // The longer session name moves the host name to the right.
    info.session_name = Some(SessionName::from("a-much-longer-session"));
    bar.mode(&info);
    let moved = bar.raw(3, 140);
    assert_ne!(bar.host_name(), [(row, columns)]);
    assert_eq!(bar.0.plugin().hovered, None);
    bar.hover((2, 139));
    assert_eq!(bar.raw(3, 140), moved);
}

/// The click opens the palette, which takes the motion events from then on.
#[test]
fn tab_bar_host_name_loses_its_highlight_when_it_is_clicked() {
    let mut bar = Bar::on("zeus");
    bar.mode(&mode(false));
    bar.tabs(&[tab(0, "main", true), tab(1, "other", false)]);
    let plain = bar.raw(1, 80);
    let host = bar.start(Target::HostName);
    let click = Event::Mouse(Mouse::LeftClick(host.0 as isize, host.1));
    let click_as = |bar: &mut Bar, viewer| {
        let opened = TypedReply::Unit(());
        bar.0.expect(run(Action::OpenSessions), opened).unwrap();
        let done = bar.0.update(viewer, click.clone()).unwrap();
        bar.0.verify().unwrap();
        done.render_requested
    };
    assert!(bar.hover(host));
    let highlighted = bar.raw(1, 80);
    assert_ne!(highlighted, plain);
    // Another viewer of a shared bar has a pointer and a palette of its own.
    bar.0.render(OTHER, 1, 80).unwrap();
    assert!(!click_as(&mut bar, OTHER));
    assert_eq!(bar.raw(1, 80), highlighted);

    assert!(click_as(&mut bar, CLIENT));
    assert_eq!(bar.raw(1, 80), plain);
    assert!(!click_as(&mut bar, CLIENT));

    // A tab stays under the pointer.
    let other = bar.start(Target::Tab(1));
    assert!(bar.hover(other));
    let highlighted = bar.raw(1, 80);
    assert_ne!(highlighted, plain);
    bar.click(other, switch(2));
    assert_eq!(bar.raw(1, 80), highlighted);
}

/// The rows of a tall tab bar without a notch.
fn tall(rows: usize) -> ModeInfo {
    let mut mode = cutout(1, 2);
    mode.top_cutout = Some(CutoutColumns::tall(rows));
    mode
}

#[test]
fn tall_tabs_without_a_notch_share_the_whole_row() {
    for height in 1..=3 {
        let mut bar = Bar::new();
        let mut info = tall(height);
        info.session_name = None;
        bar.mode(&info);
        // 91 columns between the host and the new-tab button.
        for widths in [&[91][..], &[46, 45], &[31, 30, 30], &[19, 18, 18, 18, 18]] {
            let count = widths.len();
            for active in 0..count {
                let tabs: Vec<_> = (0..count)
                    .map(|index| tab(index, "a title of several words", index == active))
                    .collect();
                bar.tabs(&tabs);
                for (line, row) in bar.cells(height, 116).iter().enumerate() {
                    // The status columns end only the middle row.
                    assert!(row.len() == 115 || (row.len() == 100 && line != (height - 1) / 2));
                    let mut start = 6;
                    for (index, width) in widths.iter().enumerate() {
                        assert!(
                            bar.regions().contains(&Region {
                                row: line,
                                columns: start..start + width,
                                target: Target::Tab(index),
                            }),
                            "{height} rows, {widths:?}: {:?}",
                            bar.regions()
                        );
                        start += width;
                    }
                }
                assert_eq!(bar.at(Target::NewTab).1, 97..100);
                if count > 1 {
                    let other = usize::from(active == 0);
                    bar.click(bar.start(Target::Tab(other)), switch(other as u32 + 1));
                }
                bar.click((height - 1, 98), NEW_TAB);
            }
        }
    }
}

#[test]
fn tall_tabs_without_a_notch_overflow_at_both_ends() {
    let mut bar = Bar::new();
    bar.mode(&tall(2));
    let mut tabs: Vec<_> = (0..20)
        .map(|index| tab(index, &format!("tab{index}"), index == 0))
        .collect();
    bar.tabs(&tabs);
    let rows = bar.render(2, 80);
    assert!(rows.concat().contains(" →") && !rows.concat().contains('←'));
    tabs[0].active = false;
    tabs[10].active = true;
    bar.tabs(&tabs);
    let rows = bar.render(2, 80);
    let text = rows.concat();
    assert!(text.contains('←') && text.contains('→'), "{rows:?}");
    assert_eq!(title(&bar, &rows, 10)[0], "tab10");
    // Both markers select the nearest hidden tab, on either row.
    let shown: Vec<_> = (0..20)
        .filter(|index| {
            let mut regions = bar.regions().iter();
            regions.any(|region| {
                region.target == Target::Tab(*index) && region.columns.len() >= MIN_TAB_WIDTH
            })
        })
        .collect();
    let (first, last) = (shown[0], *shown.last().unwrap());
    assert_eq!(shown, (first..=last).collect::<Vec<_>>());
    for row in 0..2 {
        let before = bar.at(Target::Tab(first)).1.start - 1;
        let after = bar.at(Target::Tab(last)).1.end;
        bar.click((row, before), switch(first as u32));
        bar.click((row, after), switch(last as u32 + 2));
    }
}

#[test]
fn tall_tabs_without_a_notch_keep_the_groups_in_a_row_of_their_own() {
    for height in [3, 4] {
        let mut bar = bar_with_ends("zeus", "session", "base", &tall(height));
        bar.tabs(&grouped_tabs_with_layout());
        let rows = bar.render(height, 140);
        let end = 139 - MIN_SLOT;
        for (target, plus, lines) in [
            (Target::Group(0), Target::NewGroup, 0..1),
            (Target::Tab(0), Target::NewTab, 1..height),
        ] {
            assert_eq!(bar.start(target), (lines.start, 11), "{rows:?}");
            assert_eq!(bar.at(plus).1.end, end, "{rows:?}");
            let taken = bar
                .regions()
                .iter()
                .filter(|region| region.target == target);
            assert_eq!(
                taken.map(|region| region.row).collect::<Vec<_>>(),
                lines.collect::<Vec<_>>()
            );
        }
        let text = rows.concat();
        assert!(
            text.contains("(session)") && text.contains(" BASE "),
            "{rows:?}"
        );
        assert!(!text.contains(ARROW));
        // A hint is in the middle of the bar, and the tabs do not move.
        let tabs = tab_regions(&bar);
        bar.hint(8, "hint-one");
        assert_eq!(columns_of(&bar.render(height, 140)[1], "hint-one").end, 139);
        assert_eq!(tab_regions(&bar), tabs);
    }
}

/// Whatever the width, nothing overlaps or leaves the bar, and the active tab can be reached.
#[test]
fn tall_tabs_without_a_notch_fit_every_width() {
    for (height, groups, scroll) in [
        (1, false, false),
        (2, false, true),
        (3, false, false),
        (1, true, false),
        (3, true, true),
    ] {
        let mut bar = bar_with_ends("zeus", "session", "vertical", &tall(height));
        bar.event(Event::ActivePaneScroll(scroll.then_some((2, 20))));
        for count in [1, 2, 5, 12] {
            for active in [0, count / 2, count - 1] {
                let tabs: Vec<_> = (0..count)
                    .map(|index| {
                        let mut tab = tab(index, "some title", index == active);
                        tab.active_swap_layout_name = Some("vertical".into());
                        grouped(tab, if groups { index as u32 } else { 0 }, "group")
                    })
                    .collect();
                bar.tabs(&tabs);
                for hinted in [false, true] {
                    if hinted {
                        bar.hint(8, "hint-one");
                    }
                    for columns in 1..150 {
                        let lines = height.max(if groups { 2 } else { 1 });
                        let drawn = bar.cells(lines, columns);
                        let case = format!(
                            "{height} rows, groups {groups}, {active} of {count}, {columns} columns, hint {hinted}: {:?}",
                            drawn.iter().map(|row| text(row)).collect::<Vec<_>>()
                        );
                        assert!(drawn.iter().all(|row| row.len() < columns.max(2)), "{case}");
                        for row in 0..lines {
                            let mut taken: Vec<_> = bar
                                .regions()
                                .iter()
                                .filter(|region| region.row == row)
                                .map(|region| region.columns.clone())
                                .collect();
                            taken.sort_by_key(|columns| columns.start);
                            assert!(
                                taken.windows(2).all(|pair| pair[0].end <= pair[1].start),
                                "{case}"
                            );
                            assert!(taken.iter().all(|range| range.end < columns), "{case}");
                        }
                        if columns >= 40 {
                            let shown = if groups { 0 } else { active };
                            assert!(
                                bar.regions()
                                    .iter()
                                    .any(|region| region.target == Target::Tab(shown)
                                        && region.columns.len() > 3),
                                "{case}"
                            );
                        }
                    }
                }
                assert!(bar.timer());
            }
        }
    }
}

/// At every width the label opens the list in all of its rows, also when it is shortened, and the
/// SSH mark after it does not.
#[test]
fn tall_host_name_without_a_notch_opens_the_session_list() {
    let host = "workstation";
    for height in 1..=3 {
        for over_ssh in [false, true] {
            let mut bar = Bar::on(host);
            bar.mode(&ModeInfo {
                over_ssh: Some(over_ssh),
                session_name: None,
                ..tall(height)
            });
            bar.tabs(&[tab(0, "main", true), tab(1, "other", false)]);
            let (mut whole, mut shortened, mut marked) = (0, 0, 0);
            for columns in 1..100 {
                let drawn = bar.render(height, columns);
                let row = drawn.get((height - 1) / 2).cloned().unwrap_or_default();
                let case = format!("{height} rows, {columns} columns, {over_ssh}: {drawn:?}");
                let label = (2..=host.len())
                    .rev()
                    .map(|budget| format!(" {} ", ellipsize(host, budget)))
                    .find(|label| row.starts_with(label));
                let Some(label) = label else {
                    assert_eq!(bar.host_name(), [], "{case}");
                    continue;
                };
                let end = width(&label);
                if label.contains('…') {
                    shortened += 1;
                } else {
                    whole += 1;
                }
                let expected: Vec<_> = (0..height).map(|row| (row, 0..end)).collect();
                assert_eq!(bar.host_name(), expected, "{case}");
                let has_mark = row.starts_with(&format!("{label}{SSH_ICON}"));
                marked += usize::from(has_mark);
                assert!(!has_mark || over_ssh, "{case}");
                for row in 0..height {
                    for column in 0..end {
                        bar.click((row, column), run(Action::OpenSessions));
                    }
                    for column in (end..end + MARK_COLS).filter(|_| has_mark) {
                        bar.click_does_nothing((row, column));
                    }
                }
            }
            assert!(whole > 0 && shortened > 0, "{height} rows, {over_ssh}");
            assert_eq!(marked > 0, over_ssh, "{height} rows");
        }
    }
}

#[test]
fn navigation_metadata_reports_only_group_local_left_clicks() {
    let mut bar = Bar::with_plugin("host", TabBar::bundled());
    bar.mode(&mode(false));
    let mut tabs = [
        grouped(tab(0, "same", false), 0, "other"),
        grouped(tab(1, "same", true), 1, "here"),
        grouped(tab(2, "same", false), 1, "here"),
    ];
    for (index, tab) in tabs.iter_mut().enumerate() {
        tab.incarnation = Some(index.to_string());
    }
    bar.tabs(&tabs);
    let mut bytes = bar.raw(2, 120).into_bytes();
    let layout = yinz_plugin_sdk::types::tab_bar::BarLayout::take(&mut bytes).unwrap();
    assert_eq!(layout.active, "1");
    assert_eq!(layout.hits.len(), 1);
    let hit = &layout.hits[0];
    assert_eq!(hit.target, "2");
    assert_eq!((hit.row, hit.columns.clone()), bar.at(Target::Tab(1)));
    bar.click((hit.row, hit.columns.start), switch(3));
}
