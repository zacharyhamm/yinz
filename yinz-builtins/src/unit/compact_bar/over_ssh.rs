//! The mark beside the host name for a client over SSH.
//!
//! What a frame shows is read from its text. A marker has the target of the nearest tab it hides, so
//! a target alone does not tell whether the tab is visible.

use super::*;
use crate::compact_bar::{bar_frame, cell_width, clusters, BarFrame, CompactBar};
use serde_json::{json, Value as Json};
use std::collections::BTreeMap;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    types::data::{CopyDestination, Mouse},
    v1::{Operation, Retire, Value},
    Actor, Event, PluginCommand,
};

/// The icon as [`columns`] has it, with its second column.
const MARK: &str = "🌐 ";
const NAMES: [&str; 5] = ["editor", "server", "logs", "tests", "notes"];
/// Wider than any of these bars.
const WIDEST: usize = 150;
const MODES: [InputMode; 4] = [
    InputMode::Tab,
    InputMode::Normal,
    InputMode::Locked,
    InputMode::EnterSearch,
];

fn session(input: InputMode, nested: bool) -> ModeInfo {
    let mut mode = simplified();
    mode.mode = input;
    mode.session_name = Some(SessionName::new("yinz"));
    if nested {
        mode.session_ancestry = vec![SessionName::new("parent")];
        mode.host_fullscreen = Some(true);
    }
    mode
}

/// One terminal column each: a character, or a space after a wide one.
fn columns(text: &str) -> Vec<char> {
    let mut columns = vec![];
    for (cluster, _) in clusters(text) {
        let end = columns.len() + cell_width(cluster);
        columns.extend(cluster.chars().next());
        columns.resize(end, ' ');
    }
    columns
}

struct Shown {
    frame: BarFrame,
    text: String,
    /// The tabs with a tile of their own.
    tiles: Vec<usize>,
    left_marker: bool,
    right_marker: bool,
    /// The text of the host name's click region.
    host: Option<String>,
    /// The text of the mark's region.
    mark: Option<String>,
    /// The text of the breadcrumb's click region.
    breadcrumb: Option<String>,
}

impl Shown {
    fn new(frame: BarFrame, tabs: &[TabInfo]) -> Self {
        let columns = columns(&sanitize(&frame.output));
        let mut shown = Self {
            text: columns.iter().collect(),
            frame,
            tiles: vec![],
            left_marker: false,
            right_marker: false,
            host: None,
            mark: None,
            breadcrumb: None,
        };
        for region in &shown.frame.regions {
            let label: String = columns[region.columns.clone()].iter().collect();
            match region.target {
                Target::HostName => shown.host = Some(label),
                Target::Connection => shown.mark = Some(label),
                Target::HostSession => shown.breadcrumb = Some(label),
                _ if label.contains('←') => shown.left_marker = true,
                _ if label.contains('→') => shown.right_marker = true,
                Target::Tab(position) => {
                    let index = tabs.iter().position(|tab| tab.position == position);
                    shown.tiles.push(index.unwrap());
                },
            }
        }
        shown
    }

    fn marked(&self) -> bool {
        self.text.contains(MARK)
    }

    /// The regions without the mark's.
    fn targets(&self) -> Vec<&Region> {
        let regions = self.frame.regions.iter();
        regions
            .filter(|region| region.target != Target::Connection)
            .collect()
    }

    /// The session name, which can be shortened in Locked mode. A breadcrumb is not one.
    fn session(&self) -> Option<&str> {
        let start = self.text.find('(')?;
        let shown = &self.text[start..=start + self.text[start..].find(')')?];
        let name = shown.trim_matches(['(', ')']).trim_end_matches('…');
        "yinz".starts_with(name).then_some(shown)
    }

    /// Whether this is the other bar with the mark in the columns of its session name.
    fn marked_for_session_of(&self, local: &Self) -> bool {
        local.session().is_some_and(|session| {
            let mark = format!("{MARK:0$}", cell_width(session));
            self.text == local.text.replacen(session, &mark, 1) && self.targets() == local.targets()
        })
    }

    fn hides_no_tile_of(&self, other: &Self, count: usize) -> bool {
        other.tiles.iter().all(|index| self.tiles.contains(index))
            && (!other.left_marker || self.left_marker || self.tiles.first() == Some(&0))
            && (!other.right_marker || self.right_marker || self.tiles.last() == Some(&(count - 1)))
    }
}

/// The bar for a local client and for one over SSH.
fn both(
    mode: &ModeInfo,
    tabs: &[TabInfo],
    hostname: &str,
    key: Option<&str>,
    cols: usize,
) -> [Shown; 2] {
    [
        render_bar(mode, tabs, hostname, key, false, cols),
        bar_frame(mode, tabs, hostname, key, false, cols, true),
    ]
    .map(|frame| Shown::new(frame, tabs))
}

/// Checks both bars at every width, and that the mark and its absence both occur.
fn check(mode: &ModeInfo, tabs: &[TabInfo], hostname: &str, key: Option<&str>) {
    let host: String = columns(if hostname.is_empty() {
        "Yinz"
    } else {
        hostname
    })
    .iter()
    .collect();
    let label = format!(" {:?} ", mode.mode).to_uppercase();
    let (mut marked, mut whole_without_mark) = (0, 0);
    for cols in 0..=WIDEST {
        let [local, ssh] = both(mode, tabs, hostname, key, cols);
        let case = || {
            format!(
                "{cols} columns, {label:?}, {} tabs\n{:?}\n{:?}",
                tabs.len(),
                local.text,
                ssh.text
            )
        };
        assert!(!local.marked(), "{}", case());
        assert!(
            cell_width(&sanitize(&ssh.frame.output)) <= cols,
            "{}",
            case()
        );
        let whole = local.text.starts_with(&format!(" {host} "));
        for shown in [&local, &ssh] {
            match &shown.host {
                Some(label) if whole => assert_eq!(*label, format!(" {host} "), "{}", case()),
                label => assert!(
                    !whole && label.as_ref().is_none_or(|label| label.ends_with('…')),
                    "{}",
                    case()
                ),
            }
        }
        if !ssh.marked() {
            assert_eq!(ssh.frame.output, local.frame.output, "{}", case());
            assert_eq!(ssh.frame.regions, local.frame.regions, "{}", case());
            assert_eq!(local.session(), None, "{}", case());
            whole_without_mark += usize::from(whole);
            continue;
        }
        marked += 1;
        assert_eq!(ssh.mark.as_deref(), Some("🌐  "), "{}", case());
        // Only a whole host name has the mark.
        let mark = format!(" {host} {MARK} ");
        assert!(whole && ssh.text.starts_with(&mark), "{}", case());
        assert!(ssh.hides_no_tile_of(&local, tabs.len()), "{}", case());
        // The mark after the host name never costs the mode label. In the place of the session name it
        // changes nothing else, so the label can be missing if it is without the mark.
        assert!(
            ssh.text.contains(&label) || ssh.marked_for_session_of(&local),
            "{}",
            case()
        );
        assert_eq!(ssh.breadcrumb, local.breadcrumb, "{}", case());
        if let Some(breadcrumb) = &ssh.breadcrumb {
            assert_eq!(breadcrumb, "(parent ▸ ", "{}", case());
        }
    }
    assert!(marked > 0 && whole_without_mark > 0, "{label:?} {tabs:?}");
    assert!(both(mode, tabs, hostname, key, WIDEST)[1].marked());
}

#[test]
fn over_ssh_compact_bar_mark_hides_no_visible_tab() {
    for input in MODES {
        for nested in [false, true] {
            let mode = session(input, nested);
            for (names, active) in [
                (&NAMES[..], 1),
                (&NAMES[..], 4),
                (&["a", "b", "c", "d"][..], 0),
                (&["a", "b", "c", "d"][..], 1),
                (&["a", "b", "c", "d", "e"][..], 1),
                (&["a", "b", "c", "d", "e"][..], 4),
            ] {
                let mut tabs = tabs(names, active);
                check(&mode, &tabs, "workstation", None);
                tabs[active].active_swap_layout_name = Some("vertical".into());
                check(&mode, &tabs, "workstation", Some("Ctrl y"));
            }
        }
    }
}

#[test]
fn over_ssh_compact_bar_mark_fits_every_look_and_host_name() {
    let tabs = tabs(&NAMES, 1);
    for input in [InputMode::Normal, InputMode::Locked] {
        for nested in [false, true] {
            for hostname in ["", "開発機", "workstation"] {
                let mut mode = session(input, nested);
                check(&mode, &tabs, hostname, None);
                mode.session_dimmed = Some(true);
                check(&mode, &tabs, hostname, None);
                mode.session_dimmed = None;
                mode.style.hide_session_name = true;
                check(&mode, &tabs, hostname, None);
                mode.update_arrow_fonts(true);
                check(&mode, &tabs, hostname, None);
            }
        }
    }
}

#[test]
fn over_ssh_compact_bar_gives_up_the_session_name_before_the_mark() {
    let tabs = tabs(&NAMES, 1);
    for input in [InputMode::Normal, InputMode::Locked] {
        let mode = session(input, false);
        let instead = (0..=WIDEST).any(|cols| {
            let [local, ssh] = both(&mode, &tabs, "workstation", None, cols);
            local.text.contains("(yinz)") && ssh.marked() && !ssh.text.contains("(yinz)")
        });
        assert!(instead, "{input:?}");
        let [_, ssh] = both(&mode, &tabs, "workstation", None, WIDEST);
        assert!(ssh.text.starts_with(" workstation 🌐  (yinz) "));
    }
}

/// Where the mark after the host name would hide a tab or the mode label, it takes the columns of the
/// session name, and nothing else moves.
#[test]
fn over_ssh_compact_bar_mark_takes_the_place_of_the_session_name() {
    let mode = session(InputMode::Normal, false);
    for names in [
        &NAMES[..],
        &["a", "b", "c", "d"],
        &["a", "b", "c", "d", "e"],
    ] {
        let tabs = tabs(names, 1);
        let mut found = 0;
        for cols in 0..=WIDEST {
            let [local, ssh] = both(&mode, &tabs, "workstation", None, cols);
            assert!(ssh.marked() || local.session().is_none(), "{}", local.text);
            found += usize::from(ssh.marked_for_session_of(&local));
        }
        assert!(found > 0, "{names:?}");
    }
}

/// In the columns of a long session name there is room for the mark and the start of the name. The mark
/// is there only while the mode label, which it may not cost, takes more room than the name does.
#[test]
fn over_ssh_compact_bar_mark_shortens_a_long_session_name_in_its_columns() {
    let tabs = tabs(&NAMES, 1);
    let text = |label: &str| columns(label).iter().collect::<String>();
    let search = InputMode::EnterSearch;
    for (input, name, short) in [
        (search, "a-long-window", "🌐 (a-long-wi…)"),
        // The ellipsis leaves a column that is too narrow for the next character.
        (search, "開発機の作業1", "🌐 (開発機の…) "),
        (InputMode::Normal, "notebook", "🌐 (note…)"),
        // The shortest name that is still shown, and the longest that is not.
        (InputMode::Normal, "garden", "🌐 (ga…)"),
        (InputMode::Normal, "attic", "🌐     "),
    ] {
        let mut mode = session(input, false);
        mode.session_name = Some(SessionName::new(name));
        let [whole, short] = [text(&format!("({name})")), text(short)];
        let mut found = 0;
        for cols in 0..=WIDEST {
            let [local, ssh] = both(&mode, &tabs, "mbp", None, cols);
            if local.text.contains(&whole) && ssh.targets() == local.targets() {
                found += 1;
                assert_eq!(ssh.text, local.text.replacen(&whole, &short, 1));
            }
        }
        assert!(found > 0, "{name}");
    }
}

/// Locked mode shortens the name for a local client already. The mark then stands before what is left
/// of it, in the same columns.
#[test]
fn over_ssh_compact_bar_mark_shortens_a_long_session_name_in_locked_mode() {
    let tabs = tabs(&NAMES, 1);
    let mut mode = session(InputMode::Locked, false);
    mode.session_name = Some(SessionName::new("fantastic-lizard"));
    let mut found = 0;
    for cols in 0..=WIDEST {
        let [local, ssh] = both(&mode, &tabs, "mbp", None, cols);
        if !ssh.marked() || ssh.targets() != local.targets() {
            continue;
        }
        let label = local.text.find('(').unwrap()..local.text.find(')').unwrap() + 1;
        let shown = local.text[label.clone()].chars().count();
        let (before, after) = (&local.text[..label.start], &local.text[label.end..]);
        let inside = ssh.text.strip_prefix(before);
        let inside = inside.and_then(|text| text.strip_suffix(after)).unwrap();
        assert_eq!(inside.chars().count(), shown, "{}", ssh.text);
        assert!(inside.starts_with(MARK) && inside.matches('…').count() <= 1);
        found += usize::from(inside.contains("(f"));
    }
    assert!(found > 0);
    let [_, ssh] = both(&mode, &tabs, "mbp", None, 67);
    let start = " mbp 🌐  (fantastic-li…) LOCKED ";
    assert!(ssh.text.starts_with(start), "{}", ssh.text);
}

/// A shortened host name has no mark, and neither has one with no column left. In a very narrow bar a
/// session name can still be there, and nothing then tells that bar from a local one. These are the
/// only session names without the mark.
#[test]
fn over_ssh_compact_bar_shows_a_session_name_beside_a_shortened_host_name_without_the_mark() {
    let tabs = tabs(&["editor"], 0);
    for hostname in ["workstation", "build-01.example.org", "mbp"] {
        let mut found = 0;
        for input in MODES {
            let mut mode = session(input, false);
            mode.session_name = Some(SessionName::new("y"));
            for cols in 0..=WIDEST {
                let [local, ssh] = both(&mode, &tabs, hostname, None, cols);
                if ssh.marked() || !ssh.text.contains("(y)") {
                    continue;
                }
                let shortened = ssh.host.as_ref().map(|host| host.ends_with('…'));
                assert_ne!(shortened, Some(false), "{}", ssh.text);
                found += usize::from(shortened.is_some());
                assert_eq!(ssh.frame.output, local.frame.output);
                assert_eq!(ssh.frame.regions, local.frame.regions);
            }
        }
        assert!(found > 0, "{hostname}");
    }
}

#[test]
fn over_ssh_mark_goes_before_the_tooltip_ribbon() {
    let mut tabs = tabs(&NAMES, 1);
    tabs[1].active_swap_layout_name = Some("vertical".into());
    let mode = session(InputMode::Normal, false);
    for (key, ribbon) in [(Some("Ctrl y"), " Tooltip "), (None, " VERTICAL ")] {
        let instead = (0..=WIDEST).any(|cols| {
            let [local, ssh] = both(&mode, &tabs, "workstation", key, cols);
            local.text.contains(ribbon) && ssh.marked() && !ssh.text.contains(ribbon)
        });
        assert!(instead, "{ribbon}");
        let [local, ssh] = both(&mode, &tabs, "workstation", key, WIDEST);
        assert!(ssh.marked());
        assert!(local.text.contains(ribbon) && ssh.text.contains(ribbon));
    }
}

const LOCAL: Actor = Actor {
    id: 1,
    generation: None,
};
const SSH: Actor = Actor {
    id: 2,
    generation: None,
};

/// A bar that a local viewer loaded, and its host name.
struct Bar(Harness<CompactBar>, String);

impl Bar {
    fn new(configuration: &[(&str, &str)]) -> Self {
        Self::named("workstation", configuration)
    }

    fn named(hostname: &str, configuration: &[(&str, &str)]) -> Self {
        Self::start(hostname, configuration, CompactBar::default())
    }
    fn start(hostname: &str, configuration: &[(&str, &str)], plugin: CompactBar) -> Self {
        let bar = Harness::start(plugin, parent()).unwrap();
        let mut bar = Self(bar, hostname.into());
        bar.answer_as(&LOCAL);
        let configuration: BTreeMap<_, _> = configuration
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        let done = bar.0.load(LOCAL, configuration, false).unwrap();
        assert!(done.loaded);
        bar
    }

    /// The host tells a plugin the ID of the client it acts for.
    fn answer_as(&mut self, viewer: &Actor) {
        let ids = json!({"plugin_id": 0, "yinz_pid": 1, "initial_cwd": "/",
            "client_id": viewer.id, "hostname": self.1, "host_id": "test"});
        self.0.respond_with(move |command| {
            Ok(if matches!(command, PluginCommand::GetPluginIds) {
                ids.clone()
            } else {
                Json::Null
            })
        });
    }

    fn send(&mut self, viewer: &Actor, event: Event) -> bool {
        self.answer_as(viewer);
        let done = self.0.update(viewer.clone(), event).unwrap();
        done.render_requested
    }

    fn mode(&mut self, viewer: &Actor, mode: &ModeInfo, over_ssh: Option<bool>) -> bool {
        let mut mode = mode.clone();
        mode.over_ssh = over_ssh;
        self.send(viewer, Event::ModeUpdate(mode))
    }

    fn draw(&mut self, viewer: &Actor, cols: usize) -> String {
        self.answer_as(viewer);
        let done = self.0.render(viewer.clone(), 1, cols).unwrap();
        let Ok(Value::Frame(frame)) = done.value else {
            panic!("missing frame: {done:?}")
        };
        frame
    }

    /// The commands that a click sends.
    fn clicked(&mut self, viewer: &Actor, col: usize) -> Vec<Json> {
        let before = self.0.commands().len();
        assert!(!self.send(viewer, Event::Mouse(Mouse::LeftClick(0, col))));
        self.0.commands()[before..]
            .iter()
            .map(|sent| sent.call.command.clone())
            .filter(|command| command != "GetPluginIds")
            .collect()
    }

    /// The tab that a click switches to.
    fn click(&mut self, viewer: &Actor, col: usize) -> Option<Json> {
        let sent = self.clicked(viewer, col);
        sent.iter()
            .find_map(|command| command.get("SwitchTabTo"))
            .cloned()
    }
}

#[test]
fn over_ssh_false_or_unknown_leaves_the_compact_bar_as_it_was() {
    let tabs = tabs(&NAMES, 1);
    let mode = session(InputMode::Normal, false);
    for (over_ssh, same) in [(Some(false), true), (None, true), (Some(true), false)] {
        let mut bar = Bar::new(&[]);
        bar.mode(&LOCAL, &mode, over_ssh);
        bar.send(&LOCAL, Event::TabUpdate(tabs.clone()));
        let today = render_bar(&mode, &tabs, "workstation", None, false, 120);
        assert_eq!(bar.draw(&LOCAL, 120) == today.output, same);
    }
}

/// The accepted exception: the mark is measured with the label of the current input mode. A session
/// name that is too long for the bar leaves it no other place.
#[test]
fn over_ssh_compact_mark_follows_the_mode_label() {
    let tabs = tabs(&NAMES, 1);
    let [normal, search] = [InputMode::Normal, InputMode::EnterSearch].map(|input| {
        let mut mode = session(input, false);
        mode.session_name = Some(SessionName::new("a-session-with-a-long-name"));
        mode
    });
    let mut bar = Bar::new(&[]);
    bar.send(&SSH, Event::TabUpdate(tabs.clone()));
    let mut found = false;
    for cols in 0..=WIDEST {
        bar.mode(&SSH, &normal, Some(true));
        let before = bar.draw(&SSH, cols);
        bar.mode(&SSH, &search, Some(true));
        let during = bar.draw(&SSH, cols);
        if !before.contains(MARK) || during.contains(MARK) {
            continue;
        }
        found = true;
        let local = render_bar(&search, &tabs, "workstation", None, false, cols);
        assert_eq!(during, local.output);
        bar.mode(&SSH, &normal, Some(true));
        assert_eq!(bar.draw(&SSH, cols), before);
    }
    assert!(found);
}

#[test]
fn over_ssh_shared_compact_bar_marks_each_viewer() {
    let tabs = tabs(&NAMES, 1);
    let mode = session(InputMode::Normal, false);
    let shared = ("shared", "true");
    for configuration in [&[shared][..], &[shared, ("tooltip", "Ctrl y")]] {
        let key = configuration.get(1).map(|(_, key)| *key);
        let today = render_bar(&mode, &tabs, "workstation", key, false, 120);
        let mut bar = Bar::new(configuration);
        for viewer in [LOCAL, SSH] {
            bar.send(&viewer, Event::TabUpdate(tabs.clone()));
        }
        // Whichever update came last, and whoever was drawn last.
        for updates in [[LOCAL, SSH], [SSH, LOCAL]] {
            for viewer in &updates {
                bar.mode(viewer, &mode, Some(*viewer == SSH));
            }
            for order in [[LOCAL, SSH], [SSH, LOCAL]] {
                let starts = order.map(|viewer| {
                    let frame = bar.draw(&viewer, 120);
                    assert_eq!(frame.contains(MARK), viewer == SSH, "{configuration:?}");
                    if viewer == LOCAL {
                        assert_eq!(frame, today.output);
                    }
                    let row = sanitize(&frame);
                    let (before, _) = row.split_once("logs").unwrap();
                    (viewer, cell_width(before))
                });
                assert_eq!(
                    starts[0].1.abs_diff(starts[1].1),
                    crate::connection::MARK_COLS
                );
                // Each viewer's click reaches the tab in its own frame.
                let number = json!(tabs[2].position.get() + 1);
                for (viewer, start) in &starts {
                    assert_eq!(bar.click(viewer, *start), Some(number.clone()));
                }
            }
        }

        // An update that differs in nothing else asks for a new frame, once.
        for (over_ssh, marked) in [(None, false), (Some(true), true)] {
            assert!(bar.mode(&SSH, &mode, over_ssh));
            assert!(!bar.mode(&SSH, &mode, over_ssh));
            assert_eq!(bar.draw(&SSH, 120).contains(MARK), marked);
            assert!(!bar.draw(&LOCAL, 120).contains(MARK));
        }

        // A message takes the place of the tabs for every viewer.
        let copied = Event::CopyToClipboard(CopyDestination::System);
        let row = sanitize(&bar.draw(&LOCAL, 120));
        let start = cell_width(row.split_once("logs").unwrap().0);
        assert!(bar.click(&LOCAL, start).is_some());
        assert!(bar.send(&SSH, copied));
        assert_eq!(bar.click(&LOCAL, start), None);
        assert!(bar.send(&SSH, Event::InputReceived));

        // The mark belongs to an attachment, not to a client ID.
        bar.draw(&SSH, 120);
        let retire = Operation::RetireClient(Retire { client: SSH });
        bar.0.call(None, retire).unwrap();
        for view in bar.0.plugin().views.values() {
            assert!(view.connections.is_empty());
            assert!(!view.regions.contains_key(&crate::tab_bar::viewer(&SSH)));
        }
        assert!(!bar.draw(&SSH, 120).contains(MARK));
    }
}

/// The host name's label opens the session list as far as it is drawn: whole, clipped, or not at all.
/// The mark after it does not.
#[test]
fn compact_host_name_opens_the_session_list() {
    let open_sessions = json!({"RunAction": ["OpenSessions", {}]});
    let tabs = tabs(&["a", "b"], 0);
    for (hostname, whole) in [("workstation", " workstation "), ("開発機", " 開 発 機  ")] {
        let mode = session(InputMode::Normal, true);
        let mut bar = Bar::named(hostname, &[]);
        bar.send(&LOCAL, Event::TabUpdate(tabs.clone()));
        let (mut full, mut clipped, mut gone, mut marked) = (0, 0, 0, 0);
        for viewer in [LOCAL, SSH] {
            bar.mode(&viewer, &mode, Some(viewer == SSH));
            for cols in 1..=60 {
                let row = columns(&sanitize(&bar.draw(&viewer, cols)));
                let text: String = row.iter().collect();
                // These tab names are never clipped, and the breadcrumb comes after the host name.
                let names = &row[..row.iter().position(|c| *c == '(').unwrap_or(row.len())];
                let end = if text.starts_with(whole) {
                    full += 1;
                    whole.chars().count()
                } else if let Some(last) = names.iter().position(|c| *c == '…') {
                    clipped += 1;
                    last + 1
                } else {
                    gone += 1;
                    0
                };
                marked += usize::from(text.contains(MARK));
                for col in 0..cols {
                    let sent = bar.clicked(&viewer, col);
                    let expected = col < end;
                    assert_eq!(sent == [open_sessions.clone()], expected, "{col}: {text}");
                    assert_eq!(sent.contains(&open_sessions), expected, "{col}: {text}");
                }
                if end > 0 && text.contains('▸') {
                    let start = row.iter().position(|c| *c == '(').unwrap();
                    assert_eq!(bar.clicked(&viewer, start), ["FocusHostSession"], "{text}");
                }
            }
        }
        assert!(full > 0 && clipped > 0 && gone > 0 && marked > 0);
    }
}

/// The tooltip that this frame has after the bar: its first column and its text.
fn tooltip(frame: &str, bar: &str) -> Option<(usize, String)> {
    let tooltip = frame.strip_prefix(bar).unwrap();
    let (column, text) = tooltip.strip_prefix("\x1b[1;")?.split_once('H')?;
    Some((column.parse::<usize>().unwrap() - 1, sanitize(text)))
}

#[test]
fn compact_ssh_mark_says_how_the_client_is_connected_under_the_pointer() {
    for (over_quic, predictive_echo, said) in [
        (Some(false), Some(false), " SSH only · echo prediction off "),
        (Some(true), Some(true), " QUIC · echo prediction on "),
        (None, None, " SSH "),
    ] {
        for configuration in [&[][..], &[("shared", "true")]] {
            let mut bar = Bar::named("mbp", configuration);
            let mode = ModeInfo {
                over_ssh: Some(true),
                over_quic,
                predictive_echo,
                ..session(InputMode::Normal, false)
            };
            bar.send(&SSH, Event::ModeUpdate(mode.clone()));
            bar.send(&SSH, Event::TabUpdate(tabs(&["a"], 0)));
            let hover = |col| Event::Mouse(Mouse::Hover(0, col));
            let away = usize::from(u16::MAX);
            let (mut whole, mut clipped) = (0, 0);
            for cols in 1..=120 {
                let plain = bar.draw(&SSH, cols);
                if !plain.contains(crate::connection::MARK) {
                    continue;
                }
                // The columns of the icon and of the blank after it.
                for (col, changed) in [(5, true), (6, false), (7, false)] {
                    assert_eq!(bar.send(&SSH, hover(col)), changed);
                    let (start, text) = tooltip(&bar.draw(&SSH, cols), &plain).unwrap();
                    let shown = cell_width(&text);
                    assert_eq!(shown, cell_width(said).min(cols), "{text}");
                    assert_eq!(start, 8.min(cols - shown), "{text}");
                    assert!(text == said || text.ends_with('…'), "{text}");
                    whole += usize::from(text == said);
                    clipped += usize::from(text != said);
                }
                assert_eq!(bar.clicked(&SSH, 6), Vec::<Json>::new());
                assert!(bar.send(&SSH, hover(away)));
                assert_eq!(bar.draw(&SSH, cols), plain);
            }
            assert!(whole > 0);
            assert_eq!(clipped > 0, cell_width(said) > 20, "{said}");
        }
    }
}

/// The connection can change under the pointer, and other clients of a shared bar do not see it.
#[test]
fn compact_ssh_mark_tooltip_follows_the_connection_of_its_own_client() {
    let mode = |echo| ModeInfo {
        over_ssh: Some(true),
        over_quic: Some(true),
        predictive_echo: Some(echo),
        ..session(InputMode::Normal, false)
    };
    let mut bar = Bar::named("mbp", &[("shared", "true")]);
    bar.send(&LOCAL, Event::ModeUpdate(session(InputMode::Normal, false)));
    bar.send(&SSH, Event::ModeUpdate(mode(false)));
    bar.send(&SSH, Event::TabUpdate(tabs(&["a"], 0)));
    let (local, plain) = (bar.draw(&LOCAL, 120), bar.draw(&SSH, 120));
    assert!(bar.send(&SSH, Event::Mouse(Mouse::Hover(0, 5))));
    for echo in [true, false] {
        assert!(bar.send(&SSH, Event::ModeUpdate(mode(echo))));
        assert!(!bar.send(&SSH, Event::ModeUpdate(mode(echo))));
        let (_, text) = tooltip(&bar.draw(&SSH, 120), &plain).unwrap();
        assert_eq!(text.contains("prediction on"), echo, "{text}");
        assert_eq!(bar.draw(&LOCAL, 120), local);
    }
}

fn sample(rtt_us: u64, lost_packets: u64) -> Event {
    use yinz_plugin_sdk::types::tab_bar::QuicStats;

    let stats = QuicStats {
        rtt_us,
        min_rtt_us: 500,
        sent_packets: 3000,
        lost_packets,
    };
    Event::CustomMessage(
        QuicStats::MESSAGE.into(),
        serde_json::to_string(&stats).unwrap(),
    )
}

#[test]
fn quic_stats_belong_to_each_viewer_of_a_shared_compact_bar() {
    use yinz_plugin_sdk::types::tab_bar::BarLayout;

    let mut bar = Bar::start("mbp", &[("shared", "true")], CompactBar::bundled());
    let mode = ModeInfo {
        over_ssh: Some(true),
        over_quic: Some(true),
        predictive_echo: Some(true),
        ..session(InputMode::Normal, false)
    };
    let mut tabs = tabs(&["a"], 0);
    tabs[0].incarnation = Some("first".into());
    let draw = |bar: &mut Bar, viewer, cols| {
        let mut bytes = bar.draw(viewer, cols).into_bytes();
        let layout = BarLayout::take(&mut bytes).unwrap();
        (layout.quic_tooltip, String::from_utf8(bytes).unwrap())
    };
    for viewer in [&LOCAL, &SSH] {
        bar.send(viewer, Event::ModeUpdate(mode.clone()));
        bar.send(viewer, Event::TabUpdate(tabs.clone()));
        assert!(!draw(&mut bar, viewer, 100).0);
        assert!(bar.send(viewer, Event::Mouse(Mouse::Hover(0, 5))));
        assert!(draw(&mut bar, viewer, 100).0);
    }
    assert!(bar.send(&LOCAL, sample(800, 0)));
    assert!(bar.send(&SSH, sample(101_800, 1)));
    let local = sanitize(&draw(&mut bar, &LOCAL, 100).1);
    let remote = sanitize(&draw(&mut bar, &SSH, 100).1);
    assert!(
        local.ends_with(" QUIC · RTT <1 ms (min <1 ms) · loss 0% (0/3000) · echo prediction on "),
        "{local}"
    );
    assert!(
        remote.ends_with(
            " QUIC · RTT 102 ms (min <1 ms) · loss <0.1% (1/3000) · echo prediction on "
        ),
        "{remote}"
    );
    assert!(bar.send(&LOCAL, Event::Mouse(Mouse::Hover(1, 5))));
    assert!(!draw(&mut bar, &LOCAL, 100).0);
    assert!(!bar.send(&LOCAL, sample(50_000, 2)));
    assert_eq!(sanitize(&draw(&mut bar, &SSH, 100).1), remote);
    let narrow = sanitize(&draw(&mut bar, &SSH, 32).1);
    assert!(
        narrow.ends_with(" QUIC · RTT 102 ms · echo on "),
        "{narrow}"
    );
    // Clipboard feedback replaces the bar even when the pointer hasn't moved.
    assert!(bar.send(&SSH, Event::CopyToClipboard(CopyDestination::System)));
    assert!(!bar.send(&SSH, sample(220_000, 2)));
    assert!(bar.send(&SSH, Event::InputReceived));
    let (requested, waiting) = draw(&mut bar, &SSH, 100);
    assert!(requested);
    assert!(sanitize(&waiting).ends_with(" QUIC · echo prediction on "));
}

#[test]
fn quic_stats_fit_the_viewers_side_of_a_shared_compact_bar() {
    use yinz_plugin_sdk::types::data::CutoutColumns;

    let mut bar = Bar::start("mbp", &[("shared", "true")], CompactBar::bundled());
    let mode = |top_cutout| {
        Event::ModeUpdate(ModeInfo {
            over_ssh: Some(true),
            over_quic: Some(true),
            predictive_echo: Some(true),
            top_cutout,
            ..session(InputMode::Normal, false)
        })
    };
    let notch = Some(CutoutColumns {
        start: 45,
        end: 55,
        rows: 1,
    });
    bar.send(&SSH, mode(notch));
    bar.send(&SSH, Event::TabUpdate(tabs(&["a"], 0)));
    bar.send(&LOCAL, mode(None));
    let plain = bar.draw(&SSH, 100);
    assert!(bar.send(&SSH, Event::Mouse(Mouse::Hover(0, 5))));
    let waiting = bar.draw(&SSH, 100);
    assert_eq!(
        tooltip(&waiting, &plain),
        Some((8, " QUIC · echo prediction on ".into()))
    );
    assert!(bar.send(&SSH, sample(101_800, 1)));
    let (start, text) = tooltip(&bar.draw(&SSH, 100), &plain).unwrap();
    assert_eq!(text, " QUIC · RTT 102 ms · loss <0.1% · echo on ");
    assert_eq!(start + cell_width(&text), 45);

    // Even the shortest reading must be clipped before the cutout.
    bar.send(
        &SSH,
        mode(Some(CutoutColumns {
            start: 10,
            end: 20,
            rows: 1,
        })),
    );
    let (start, text) = tooltip(&bar.draw(&SSH, 100), &plain).unwrap();
    assert!(text.ends_with('…'));
    assert_eq!(start + cell_width(&text), 10);

    assert!(bar.send(&SSH, mode(None)));
    bar.send(&LOCAL, mode(notch));
    for (cols, expected) in [
        (27, " QUIC RTT 102 ms · echo on "),
        (28, " QUIC RTT 102 ms · echo on "),
        (29, " QUIC · RTT 102 ms · echo on "),
        (42, " QUIC · RTT 102 ms · loss <0.1% · echo on "),
        (53, " QUIC · RTT 102 ms · loss <0.1% · echo prediction on "),
        (54, " QUIC · RTT 102 ms (min <1 ms) · loss <0.1% · echo on "),
        (62, " QUIC · RTT 102 ms (min <1 ms) · loss <0.1% · echo on "),
        (
            63,
            " QUIC · RTT 102 ms (min <1 ms) · loss <0.1% (1/3000) · echo on ",
        ),
    ] {
        let shown = sanitize(&bar.draw(&SSH, cols));
        assert!(shown.ends_with(expected), "{cols}: {shown}");
    }
    // A longer RTT can leave room only for the original prediction status.
    assert!(bar.send(&SSH, sample(1_234_000, 1)));
    assert!(sanitize(&bar.draw(&SSH, 27)).ends_with(" QUIC · echo prediction on "));
}

/// The mark is only in the first row, and the pointer can be above or below it.
#[test]
fn compact_ssh_mark_tooltip_needs_the_pointer_in_the_row_of_the_mark() {
    let mode = ModeInfo {
        over_ssh: Some(true),
        ..session(InputMode::Normal, false)
    };
    let mut bar = Bar::named("mbp", &[]);
    bar.send(&SSH, Event::ModeUpdate(mode));
    bar.send(&SSH, Event::TabUpdate(tabs(&["a"], 0)));
    let plain = bar.draw(&SSH, 120);
    for row in [-1, 1] {
        assert!(!bar.send(&SSH, Event::Mouse(Mouse::Hover(row, 5))));
        assert_eq!(bar.draw(&SSH, 120), plain);
        assert!(bar.send(&SSH, Event::Mouse(Mouse::Hover(0, 5))));
        assert!(tooltip(&bar.draw(&SSH, 120), &plain).is_some());
        assert!(bar.send(&SSH, Event::Mouse(Mouse::Hover(row, 5))));
        assert_eq!(bar.draw(&SSH, 120), plain);
    }
}

#[test]
fn navigation_metadata_matches_each_compact_bar_click() {
    let mut bar = Bar::start("host", &[("shared", "true")], CompactBar::bundled());
    let mut tabs = tabs(&NAMES, 1);
    for tab in &mut tabs {
        tab.incarnation = Some((tab.position.get() + 1).to_string());
    }
    for viewer in [LOCAL, SSH] {
        bar.send(&viewer, Event::TabUpdate(tabs.clone()));
        bar.mode(
            &viewer,
            &session(InputMode::Normal, false),
            Some(viewer == SSH),
        );
        let mut bytes = bar.draw(&viewer, 120).into_bytes();
        let layout = yinz_plugin_sdk::types::tab_bar::BarLayout::take(&mut bytes).unwrap();
        assert!(!layout.hits.is_empty());
        for column in 0..120 {
            let target = layout
                .hits
                .iter()
                .find(|h| h.columns.contains(&column))
                .map(|h| json!(h.target.parse::<usize>().unwrap()));
            assert_eq!(target, bar.click(&viewer, column));
        }
    }
}
