//! The mark beside the host name for a client over SSH.
//!
//! What a frame shows is read from its text. A marker has the target of the nearest tab it hides, so
//! a target alone does not tell whether the tab is visible.

use super::*;

const LOCAL: Actor = CLIENT;
const SSH: Actor = OTHER;
/// The icon as [`cells`] has it, with its second column.
const MARK: &str = "🌐 ";
/// The session name as the bar shows it, except in a breadcrumb.
const SESSION: &str = "(yinz)";
const NAMES: [&str; 5] = ["editor", "server", "logs", "tests", "notes"];
const NOTCH_WIDTH: usize = 18;

/// Where the cutout is, if the bar has one.
#[derive(Clone, Copy, Debug)]
enum Notch {
    None,
    /// In the middle of the bar.
    Centered(usize),
    /// From this column, over this many rows.
    From(usize, usize),
    /// Tall rows that hide nothing.
    Tall(usize),
}

impl Notch {
    fn cutout(self, columns: usize) -> Option<CutoutColumns> {
        let (start, rows) = match self {
            Self::None => return None,
            Self::Centered(rows) => (columns.saturating_sub(NOTCH_WIDTH) / 2, rows),
            Self::From(start, rows) => (start, rows),
            Self::Tall(rows) => return Some(CutoutColumns::tall(rows)),
        };
        Some(CutoutColumns {
            start,
            end: start + NOTCH_WIDTH,
            rows,
        })
    }
}

/// A shared bar with a viewer over SSH and a local one, who differ in nothing else.
struct Pair {
    bar: Bar,
    hostname: String,
    mode: ModeInfo,
    tabs: Vec<TabInfo>,
    notch: Notch,
    rows: usize,
}

/// The tabs or groups in a row of the bar, read from its text.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Strip {
    /// Those with a tile of their own.
    tiles: Vec<usize>,
    left_marker: bool,
    right_marker: bool,
    count: usize,
}

impl Strip {
    fn hides_no_tile_of(&self, other: &Self) -> bool {
        other.tiles.iter().all(|index| self.tiles.contains(index))
            && (!other.left_marker || self.left_marker || self.tiles.first() == Some(&0))
            && (!other.right_marker
                || self.right_marker
                || self.tiles.last() == Some(&(self.count - 1)))
    }

    /// Those that a click can reach, or a marker stands for.
    fn routes(&self) -> Vec<usize> {
        let (Some(first), Some(last)) = (self.tiles.first(), self.tiles.last()) else {
            return vec![];
        };
        (0..self.count)
            .filter(|index| {
                self.tiles.contains(index)
                    || (index < first && self.left_marker)
                    || (index > last && self.right_marker)
            })
            .collect()
    }
}

#[derive(Debug)]
struct Shown {
    raw: String,
    rows: Vec<String>,
    /// Without those of the mark.
    regions: Vec<Region>,
    mark: Vec<Region>,
    tabs: Strip,
    groups: Strip,
    buttons: Vec<Target>,
    breadcrumb: bool,
}

impl Shown {
    fn has(&self, text: &str) -> bool {
        self.rows.iter().any(|row| row.contains(text))
    }

    fn marked(&self) -> bool {
        self.has(MARK)
    }

    /// Checks that the host name's target is its label, without the mark. Where it is alone in several
    /// rows, the target is there in all of them.
    fn check_host_name(&self, hostname: &str, case: &dyn Fn() -> String) {
        let regions = self.regions.iter();
        let regions = regions.filter(|region| region.target == Target::HostName);
        let shown: Vec<_> = regions
            .map(|region| {
                let row = self.rows[region.row].chars();
                let shown: String = row
                    .skip(region.columns.start)
                    .take(region.columns.len())
                    .collect();
                (&region.columns, shown)
            })
            .collect();
        let whole = format!(" {hostname} ");
        let mut labels = shown.iter().filter(|(_, text)| !text.trim().is_empty());
        let label = labels.next();
        assert_eq!(labels.next(), None, "{}", case());
        assert!(
            shown.iter().all(|(columns, _)| *columns == shown[0].0),
            "{}",
            case()
        );
        if self.has(&whole) {
            assert_eq!(label.map(|(_, text)| text), Some(&whole), "{}", case());
        } else {
            let shortened = |text: &String| text.starts_with(' ') && text.ends_with("… ");
            assert!(
                label.is_none_or(|(_, text)| shortened(text))
                    && label.is_some() != shown.is_empty(),
                "{}",
                case()
            );
        }
    }

    /// Checks that the mark's target is the icon and the blank after it, in one row or in all of them.
    fn check_mark(&self, case: &dyn Fn() -> String) {
        assert_eq!(self.marked(), !self.mark.is_empty(), "{}", case());
        let texts = self.mark.iter().map(|region| {
            assert_eq!(region.columns, self.mark[0].columns, "{}", case());
            let row = self.rows[region.row].chars().skip(region.columns.start);
            row.take(region.columns.len()).collect::<String>()
        });
        let shown: Vec<_> = texts.filter(|text| !text.trim().is_empty()).collect();
        assert!(
            !self.marked() || shown == [SSH_ICON],
            "{shown:?}: {}",
            case()
        );
    }

    /// Whether this is the other bar with the mark in the columns of its session name.
    fn marked_for_session_of(&self, local: &Self) -> bool {
        let blank =
            |row: &String, shown: &str| row.replace(shown, &" ".repeat(shown.chars().count()));
        local.has(SESSION)
            && self.marked()
            && self.regions == local.regions
            && self.rows.len() == local.rows.len()
            && self.rows.iter().zip(&local.rows).all(|(row, local)| {
                let session = local.find(SESSION).map(|start| width(&local[..start]));
                let mark = row.find(MARK).map(|start| width(&row[..start]));
                let inside = match (session, mark) {
                    (Some(session), Some(mark)) => {
                        // The name has a blank on both sides over several rows.
                        (session.saturating_sub(1)..=session + SESSION.len() - ICON_COLS + 1)
                            .contains(&mark)
                    },
                    (session, mark) => session.is_none() && mark.is_none(),
                };
                inside && blank(row, MARK) == blank(local, SESSION)
            })
    }
}

impl Pair {
    fn new(hostname: &str, mode: ModeInfo, tabs: Vec<TabInfo>, notch: Notch, rows: usize) -> Self {
        let mut pair = Self {
            bar: Bar::on(hostname),
            hostname: if hostname.is_empty() {
                "Yinz".into()
            } else {
                text(&cells(hostname, ""))
            },
            mode,
            tabs,
            notch,
            rows,
        };
        pair.bar.event(Event::InitialKeybinds(swap_keybinds()));
        pair.modes(100);
        for viewer in [LOCAL, SSH] {
            pair.send(viewer, Event::TabUpdate(pair.tabs.clone()));
        }
        pair
    }

    fn send(&mut self, viewer: Actor, event: Event) -> bool {
        let done = self.bar.0.update(viewer, event).unwrap();
        self.bar.0.verify().unwrap();
        done.render_requested
    }

    fn modes(&mut self, columns: usize) {
        self.mode.top_cutout = self.notch.cutout(columns);
        for (viewer, over_ssh) in [(LOCAL, Some(false)), (SSH, Some(true))] {
            let mut mode = self.mode.clone();
            mode.over_ssh = over_ssh;
            self.send(viewer, Event::ModeUpdate(mode));
        }
    }

    fn draw(&mut self, viewer: Actor, columns: usize) -> Shown {
        if self.mode.top_cutout != self.notch.cutout(columns) {
            self.modes(columns);
        }
        let key = super::viewer(&viewer);
        let raw = frame_for(&mut self.bar, viewer, self.rows, columns);
        let arrow = edge(&self.bar.0.plugin().mode);
        let drawn: Vec<_> = raw
            .split("\r\n")
            .filter(|_| !raw.is_empty())
            .map(|row| cells(row, arrow))
            .collect();
        let regions = self.bar.0.plugin().regions[&key].iter().cloned();
        let (mark, regions): (Vec<_>, Vec<_>) =
            regions.partition(|region| region.target == Target::Connection);
        let mut groups: Vec<_> = self.tabs.iter().map(|tab| group(tab).id).collect();
        groups.dedup();
        let active = self.tabs.iter().find(|tab| tab.active).map(group).unwrap();
        let tabs = self.tabs.iter().filter(|tab| group(tab).id == active.id);
        let mut shown = Shown {
            tabs: Strip {
                count: tabs.count(),
                ..Default::default()
            },
            groups: Strip {
                count: groups.len(),
                ..Default::default()
            },
            buttons: vec![],
            breadcrumb: false,
            rows: drawn.iter().map(|row| text(row)).collect(),
            regions: regions.clone(),
            mark,
            raw,
        };
        for region in &regions {
            let (strip, index) = match region.target {
                Target::Tab(index) => (&mut shown.tabs, index),
                Target::Group(index) => (&mut shown.groups, index),
                Target::HostName | Target::Connection => continue,
                Target::HostSession => {
                    shown.breadcrumb = true;
                    continue;
                },
                button => {
                    shown.buttons.push(button);
                    continue;
                },
            };
            // The label of a tile over several rows is in only one of them.
            let mut label = regions
                .iter()
                .filter(|other| (other.target, &other.columns) == (region.target, &region.columns))
                .flat_map(|region| &drawn[region.row][region.columns.clone()]);
            match label.find_map(|(character, _)| ['←', '→'].iter().find(|c| *c == character)) {
                Some('←') => strip.left_marker = true,
                Some(_) => strip.right_marker = true,
                None if strip.tiles.contains(&index) => {},
                None => strip.tiles.push(index),
            }
        }
        shown
    }

    fn describe(&self, columns: usize) -> String {
        format!(
            "{columns} columns, {:?}, {} rows, {:?} mode, host {:?}, tabs {:?}",
            self.notch,
            self.rows,
            self.mode.mode,
            self.hostname,
            self.tabs
                .iter()
                .map(|tab| (tab.active, tab.active_swap_layout_name.as_deref()))
                .collect::<Vec<_>>(),
        )
    }

    /// Checks both viewers' bars at every width, and that the mark occurs, as does a whole host name
    /// without it. Over several rows without groups the session name is under the host name, and the
    /// mark has room wherever that line is shown.
    fn check(&mut self) {
        let (mut marked, mut whole_without_mark) = (0, 0);
        for columns in 1..=WIDEST {
            let local = self.draw(LOCAL, columns);
            let ssh = self.draw(SSH, columns);
            let case = || {
                format!(
                    "{}\n{:#?}\n{:#?}",
                    self.describe(columns),
                    local.rows,
                    ssh.rows
                )
            };
            for row in local.rows.iter().chain(&ssh.rows) {
                assert!(row.chars().count() < columns.max(1), "{}", case());
            }
            for shown in [&local, &ssh] {
                shown.check_host_name(&self.hostname, &case);
                shown.check_mark(&case);
            }
            assert!(!local.marked(), "{}", case());
            let whole = local.has(&format!(" {} ", self.hostname));
            if !ssh.marked() {
                // Without the mark there is nothing to tell the bars apart, so there is no room for a
                // session name either.
                assert_eq!(ssh.raw, local.raw, "{}", case());
                assert!(!local.has(SESSION), "{}", case());
                whole_without_mark += usize::from(whole);
                continue;
            }
            marked += 1;
            // Only a whole host name has the mark, and only once. It is after the host name, or else in
            // the place of the session name, which can be under the host name.
            let mark = format!(" {} {MARK} ", self.hostname);
            let for_session = ssh.marked_for_session_of(&local);
            // With fixed columns the host name is shortened before the mark goes.
            let shortened = !matches!(self.notch, Notch::None) && ssh.has(&format!("… {MARK} "));
            assert!(
                (whole && (ssh.has(&mark) || for_session)) || shortened,
                "{}",
                case()
            );
            assert_eq!(ssh.rows.concat().matches(MARK).count(), 1, "{}", case());
            for (ssh, local) in [(&ssh.tabs, &local.tabs), (&ssh.groups, &local.groups)] {
                if matches!(self.notch, Notch::None) {
                    assert!(ssh.hides_no_tile_of(local), "{}", case());
                } else {
                    // The names have fixed columns there, so the mark can move tabs behind a marker.
                    let reached = ssh.routes();
                    let mut expected = local.routes().into_iter();
                    assert!(expected.all(|index| reached.contains(&index)), "{}", case());
                }
            }
            for button in &local.buttons {
                assert!(ssh.buttons.contains(button), "{button:?}: {}", case());
            }
            assert!(ssh.breadcrumb || !local.breadcrumb, "{}", case());
        }
        assert!(marked > 0, "never marked: {}", self.describe(WIDEST));
        let several_rows = self.notch.cutout(0).is_some_and(|cutout| cutout.rows > 1);
        assert!(
            whole_without_mark > 0 || several_rows,
            "always marked: {}",
            self.describe(WIDEST)
        );
        assert!(self.draw(SSH, WIDEST).marked());
    }
}

/// Wider than any of these bars.
const WIDEST: usize = 170;

fn frame_for(bar: &mut Bar, viewer: Actor, rows: usize, columns: usize) -> String {
    let done = bar.0.render(viewer, rows, columns).unwrap();
    bar.0.verify().unwrap();
    let Ok(Value::Frame(frame)) = done.value else {
        panic!("missing frame: {done:?}")
    };
    frame
}

/// The tabs, with this swap layout in the active one and that one in the others.
fn tabs(active: usize, layout: Option<&str>, others: Option<&str>) -> Vec<TabInfo> {
    NAMES
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let mut tab = tab(index, name, index == active);
            let layout = if tab.active { layout } else { others };
            tab.active_swap_layout_name = layout.map(Into::into);
            tab
        })
        .collect()
}

/// The first three tabs in one group, the others in groups of their own.
fn in_groups(tabs: Vec<TabInfo>) -> Vec<TabInfo> {
    let groups = [
        (0, "work"),
        (0, "work"),
        (0, "work"),
        (1, "play"),
        (2, "other"),
    ];
    tabs.into_iter()
        .zip(groups)
        .map(|(tab, (id, name))| grouped(tab, id, name))
        .collect()
}

fn session(input: InputMode) -> ModeInfo {
    let mut mode = mode(false);
    mode.session_name = Some(SessionName::from("yinz"));
    mode.mode = input;
    // As in the default configuration, the keys are bound in the normal mode only.
    mode.base_mode = Some(InputMode::Normal);
    mode
}

/// The input mode with the swap layouts of the active tab and of the others.
const LAYOUTS: [(InputMode, Option<&str>, Option<&str>); 4] = [
    (InputMode::Normal, None, None),
    (InputMode::Normal, Some("base"), Some("vertical")),
    (InputMode::Locked, Some("base"), Some("base")),
    (InputMode::Locked, Some("vertical"), Some("vertical")),
];

/// The second and the last tab active, with each of the swap layouts.
fn layouts() -> impl Iterator<Item = (ModeInfo, Vec<TabInfo>)> {
    LAYOUTS.into_iter().flat_map(|(input, layout, others)| {
        [1, 4].map(|active| (session(input), tabs(active, layout, others)))
    })
}

/// A nested session, a dimmed bar, no host name, and wide characters in it.
fn variants() -> Vec<(&'static str, ModeInfo)> {
    let mut dimmed = session(InputMode::Normal);
    dimmed.session_dimmed = Some(true);
    vec![
        ("workstation", nested(session(InputMode::Normal))),
        ("workstation", nested(session(InputMode::Locked))),
        ("workstation", dimmed),
        ("", session(InputMode::Normal)),
        ("開発機", session(InputMode::Normal)),
    ]
}

#[test]
fn over_ssh_tab_bar_mark_hides_no_visible_tab_or_group_in_one_row() {
    for (mode, tabs) in layouts() {
        Pair::new("workstation", mode, tabs, Notch::None, 1).check();
    }
    for (hostname, mode) in variants() {
        for arrow_fonts in [false, true] {
            let mut mode = mode.clone();
            mode.capabilities.arrow_fonts = arrow_fonts;
            let tabs = tabs(1, Some("base"), None);
            Pair::new(hostname, mode, tabs, Notch::None, 1).check();
        }
    }
}

#[test]
fn over_ssh_tab_bar_mark_hides_no_visible_tab_or_group_under_a_group_row() {
    for (mode, tabs) in layouts() {
        Pair::new("workstation", mode, in_groups(tabs), Notch::None, 2).check();
    }
    for (hostname, mode) in variants() {
        let tabs = in_groups(tabs(1, Some("base"), None));
        Pair::new(hostname, mode, tabs, Notch::None, 2).check();
    }
}

/// Runs `check` for each of these bars beside a notch. With groups, the tabs take a row under a notch
/// that is one row high.
fn check_beside(
    notch: Notch,
    groups: bool,
    bars: impl IntoIterator<Item = (&'static str, ModeInfo, Vec<TabInfo>)>,
) {
    let rows = notch.cutout(0).map_or(1, |cutout| cutout.rows);
    for (hostname, mode, tabs) in bars {
        let (rows, tabs) = if groups {
            (rows.max(2), in_groups(tabs))
        } else {
            (rows, tabs)
        };
        Pair::new(hostname, mode, tabs, notch, rows).check();
    }
}

fn layouts_beside(notch: Notch, groups: bool) {
    let bars = layouts().map(|(mode, tabs)| ("workstation", mode, tabs));
    check_beside(notch, groups, bars);
}

fn variants_beside(notch: Notch, groups: bool) {
    let bars = variants().into_iter();
    let bars = bars.map(|(hostname, mode)| (hostname, mode, tabs(1, Some("base"), None)));
    check_beside(notch, groups, bars);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_every_tab_and_group_in_reach_beside_a_notch() {
    layouts_beside(Notch::Centered(1), false);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_every_tab_and_group_in_reach_beside_an_uncentered_notch() {
    layouts_beside(Notch::From(34, 1), false);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_nested_dimmed_and_wide_bars_in_reach_beside_a_notch() {
    variants_beside(Notch::Centered(1), false);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_every_tab_and_group_in_reach_beside_a_notch_of_two_rows() {
    layouts_beside(Notch::Centered(2), false);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_every_tab_and_group_in_reach_beside_an_uncentered_notch_of_two_rows()
{
    layouts_beside(Notch::From(34, 2), false);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_nested_dimmed_and_wide_bars_in_reach_beside_a_notch_of_two_rows() {
    variants_beside(Notch::Centered(2), false);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_every_tab_and_group_in_reach_beside_a_notch_of_three_rows() {
    layouts_beside(Notch::Centered(3), false);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_every_tab_and_group_in_reach_beside_an_uncentered_notch_of_three_rows(
) {
    layouts_beside(Notch::From(34, 3), false);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_nested_dimmed_and_wide_bars_in_reach_beside_a_notch_of_three_rows() {
    variants_beside(Notch::Centered(3), false);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_every_tab_and_group_in_reach_with_groups_beside_a_notch() {
    layouts_beside(Notch::Centered(1), true);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_every_tab_and_group_in_reach_with_groups_beside_an_uncentered_notch()
{
    layouts_beside(Notch::From(34, 1), true);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_nested_dimmed_and_wide_bars_in_reach_with_groups_beside_a_notch() {
    variants_beside(Notch::Centered(1), true);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_every_tab_and_group_in_reach_with_groups_beside_a_notch_of_two_rows()
{
    layouts_beside(Notch::Centered(2), true);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_every_tab_and_group_in_reach_with_groups_beside_an_uncentered_notch_of_two_rows(
) {
    layouts_beside(Notch::From(34, 2), true);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_nested_dimmed_and_wide_bars_in_reach_with_groups_beside_a_notch_of_two_rows(
) {
    variants_beside(Notch::Centered(2), true);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_every_tab_and_group_in_reach_with_groups_beside_a_notch_of_three_rows(
) {
    layouts_beside(Notch::Centered(3), true);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_every_tab_and_group_in_reach_with_groups_beside_an_uncentered_notch_of_three_rows(
) {
    layouts_beside(Notch::From(34, 3), true);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_nested_dimmed_and_wide_bars_in_reach_with_groups_beside_a_notch_of_three_rows(
) {
    variants_beside(Notch::Centered(3), true);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_every_tab_and_group_in_reach_in_a_tall_row() {
    layouts_beside(Notch::Tall(1), false);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_every_tab_and_group_in_reach_in_two_tall_rows() {
    layouts_beside(Notch::Tall(2), false);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_nested_dimmed_and_wide_bars_in_reach_in_two_tall_rows() {
    variants_beside(Notch::Tall(2), false);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_every_tab_and_group_in_reach_with_groups_in_two_tall_rows() {
    layouts_beside(Notch::Tall(2), true);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_every_tab_and_group_in_reach_with_groups_in_three_tall_rows() {
    layouts_beside(Notch::Tall(3), true);
}

#[test]
fn over_ssh_tab_bar_mark_keeps_nested_dimmed_and_wide_bars_in_reach_with_groups_in_three_tall_rows()
{
    variants_beside(Notch::Tall(3), true);
}

/// The frames of `tab_bar_flows_its_parts_around_a_top_row_cutout` and
/// `top_row_cutout_applies_to_groups_only`.
#[test]
fn over_ssh_false_or_unknown_leaves_the_tab_bar_as_it_was() {
    let mut plain = mode(true);
    plain.session_name = Some(SessionName::from("s"));
    let names = ["alpha", "bravo", "charlie", "delta", "echo"];
    let one_row: Vec<_> = (0..)
        .zip(names)
        .map(|(index, name)| tab(index, name, index == 0))
        .collect();
    let groups = vec![
        grouped(tab(0, "first", true), 0, "Project"),
        grouped(tab(1, "second", false), 1, "Other"),
    ];
    for (tabs, rows, hint, expected) in [
        (one_row, 1, true, 17995623865387972878),
        (groups, 2, false, 6152978277530256148),
    ] {
        for (over_ssh, same) in [(Some(false), true), (None, true), (Some(true), false)] {
            let mut bar = Bar::new();
            let mut mode = plain.clone();
            mode.over_ssh = over_ssh;
            bar.mode(&mode);
            bar.tabs(&tabs);
            if hint {
                bar.hint(4, "HINT");
            }
            let frame = bar.raw(rows, 100);
            assert_eq!(fingerprint(&unmarked(&frame)) == expected, same, "{frame}");
        }
    }
}

#[test]
fn over_ssh_tab_bar_gives_up_the_session_name_then_the_mark_then_part_of_the_host_name() {
    let mut pair = Pair::new(
        "workstation",
        session(InputMode::Normal),
        tabs(1, None, None),
        Notch::None,
        1,
    );
    let (mut without_session, mut without_mark, mut shortened) = (0, 0, 0);
    for columns in 1..=WIDEST {
        let local = pair.draw(LOCAL, columns);
        let ssh = pair.draw(SSH, columns);
        // The local bar has the session name, and the other one has the mark without it.
        without_session += usize::from(local.has(SESSION) && ssh.marked() && !ssh.has(SESSION));
        assert!(ssh.marked() || !ssh.has(SESSION), "{ssh:?}");
        without_mark += usize::from(ssh.has(" workstation ") && !ssh.marked());
        if ssh.has("wor") && ssh.has("…") && !ssh.has(" workstation ") {
            shortened += 1;
            assert!(!ssh.marked());
        }
    }
    assert!(without_session > 0 && without_mark > 0 && shortened > 0);
    let wide = pair.draw(SSH, WIDEST);
    assert!(
        wide.rows[0].starts_with(" workstation 🌐  (yinz) "),
        "{wide:?}"
    );
}

/// Where a bar with the mark after the host name would show other tabs or lose a button, the mark takes
/// the columns of the session name, and nothing else moves.
#[test]
fn over_ssh_tab_bar_mark_takes_the_place_of_the_session_name() {
    let mut pair = Pair::new(
        "workstation",
        session(InputMode::Normal),
        tabs(1, None, None),
        Notch::None,
        1,
    );
    let (local, ssh) = (pair.draw(LOCAL, 64), pair.draw(SSH, 64));
    let plain = |shown: &Shown| shown.rows[0].replace('\u{e0b0}', "|");
    assert_eq!(
        plain(&local),
        " workstation (yinz) | editor || server || logs || +2 → || + |"
    );
    assert_eq!(
        plain(&ssh),
        " workstation 🌐      | editor || server || logs || +2 → || + |"
    );
    assert!(ssh.marked_for_session_of(&local));

    // Over two rows the mark is centered under the host name, as the session name is.
    for (mode, tabs) in layouts() {
        let mut pair = Pair::new("workstation", mode, tabs, Notch::Centered(2), 2);
        let found = (1..=WIDEST).any(|columns| {
            let (local, ssh) = (pair.draw(LOCAL, columns), pair.draw(SSH, columns));
            let under = ssh
                .rows
                .last()
                .is_some_and(|row| row.starts_with("     🌐       "));
            under && ssh.rows[0].starts_with(" workstation ") && ssh.marked_for_session_of(&local)
        });
        assert!(found, "{}", pair.describe(WIDEST));
    }
}

#[test]
fn over_ssh_tab_bar_never_shows_a_session_name_without_the_mark() {
    for hostname in ["mbp", "build-01.example.org"] {
        for count in 1..=8 {
            for active in BTreeSet::from([0, count / 2, count - 1]) {
                let tabs: Vec<_> = (0..count)
                    .map(|index| {
                        let name = NAMES[index % NAMES.len()];
                        let mut tab = tab(index, name, index == active);
                        tab.active_swap_layout_name = Some("base".into());
                        tab
                    })
                    .collect();
                let mode = session(InputMode::Normal);
                let mut pair = Pair::new(hostname, mode, tabs, Notch::None, 1);
                for columns in (30..=130).step_by(3) {
                    let (local, ssh) = (pair.draw(LOCAL, columns), pair.draw(SSH, columns));
                    let case = || format!("{}\n{local:?}\n{ssh:?}", pair.describe(columns));
                    assert!(ssh.marked() || !local.has(SESSION), "{}", case());
                    assert!(ssh.tabs.hides_no_tile_of(&local.tabs), "{}", case());
                }
            }
        }
    }
}

/// Checks that where the mark takes the columns of this session name, the bar shows `short` there and
/// is otherwise the local one. Returns at how many widths this occurs. The mark after the host name has
/// the whole name after it, or none.
fn check_short_name(hostname: &str, name: &str, short: &str, notch: Notch, rows: usize) -> usize {
    let mut mode = session(InputMode::Normal);
    mode.session_name = Some(SessionName::from(name));
    let mut pair = Pair::new(hostname, mode, tabs(1, Some("base"), None), notch, rows);
    let [whole, short] = [&format!("({name}) "), short].map(|label| text(&cells(label, "")));
    assert_eq!(whole.chars().count(), short.chars().count());
    let mut found = 0;
    for columns in 1..=WIDEST {
        let (local, ssh) = (pair.draw(LOCAL, columns), pair.draw(SSH, columns));
        let case = || format!("{}\n{local:#?}\n{ssh:#?}", pair.describe(columns));
        assert!(!local.has(MARK) && !local.has(&short), "{}", case());
        if !ssh.marked() {
            assert_eq!(ssh.raw, local.raw, "{}", case());
            assert!(!local.has(&whole), "{}", case());
            continue;
        }
        if !ssh.has(&format!("{SSH_ICON}(")) || ssh.has(&whole) {
            // Beside a notch the host name is shortened before the mark goes, but not while the mark has
            // room in the columns of the session name. The left side can be too narrow for a tab, and
            // then nothing moves for the mark.
            let no_session = !matches!(notch, Notch::None) && !local.has(&whole);
            assert!(
                ssh.has(&format!(" {} {MARK} ", pair.hostname))
                    || (no_session && ssh.has(&format!("… {MARK} "))),
                "{}",
                case()
            );
            // In a single row, blanks after the mark would leave everything where it was.
            assert!(
                rows > 1 || no_session || ssh.regions != local.regions,
                "{}",
                case()
            );
            continue;
        }
        found += 1;
        assert_eq!(ssh.regions, local.regions, "{}", case());
        let expected: Vec<_> = local
            .rows
            .iter()
            .map(|row| row.replacen(&whole, &short, 1))
            .collect();
        assert_eq!(ssh.rows, expected, "{}", case());
    }
    found
}

#[test]
fn over_ssh_tab_bar_mark_shortens_a_long_session_name_in_its_columns() {
    let lizard = ("mbp", "fantastic-lizard", "🌐 (fantastic-li…) ");
    let notebooks = ("workstation", "notebooks", "🌐 (noteb…) ");
    // The ellipsis leaves a column that is too narrow for the next character.
    let wide = ("mbp", "開発機の作業場1", "🌐 (開発機の作…)  ");
    // The heart is wider as text than in the grid, and the shortened name leaves it out. The layout
    // still has to measure the label like the whole name.
    let heart = ("mbp", "dashboard-❤\u{fe0f}", "🌐 (dashboa…) ");
    // The shortest name that is still shown, and the longest that is not.
    let six = ("workstation", "garden", "🌐 (ga…) ");
    let five = ("workstation", "attic", "🌐      ");
    for (bar, notch, rows) in [
        (lizard, Notch::None, 1),
        (notebooks, Notch::Centered(2), 2),
        (notebooks, Notch::Centered(3), 3),
        (notebooks, Notch::Tall(2), 2),
        (wide, Notch::None, 1),
        (heart, Notch::None, 1),
        (six, Notch::None, 1),
    ] {
        let (hostname, name, short) = bar;
        let found = check_short_name(hostname, name, short, notch, rows);
        assert!(found > 0, "{bar:?}, {notch:?}");
    }
    // In one row with fixed columns, the mark fits after the host name wherever the session name does.
    for notch in [Notch::Centered(1), Notch::Tall(1)] {
        for (hostname, name, short) in [lizard, notebooks] {
            assert_eq!(check_short_name(hostname, name, short, notch, 1), 0);
        }
    }

    let row = |(hostname, name, _): (&str, &str, &str), columns| {
        let mut mode = session(InputMode::Normal);
        mode.session_name = Some(SessionName::from(name));
        let tabs = tabs(1, Some("base"), Some("base"));
        let mut pair = Pair::new(hostname, mode, tabs, Notch::None, 1);
        let [local, ssh] = [LOCAL, SSH].map(|viewer| pair.draw(viewer, columns));
        (local, ssh)
    };
    let plain = |shown: &Shown| shown.rows[0].replace('\u{e0b0}', "|");
    let (_, ssh) = row(lizard, 54);
    assert_eq!(
        plain(&ssh),
        " mbp 🌐  (fantastic-li…) | editor || server || +3 → |"
    );
    // The mark and the name keep the looks that they have after the host name.
    let looks = cells(&ssh.raw, "");
    let host = &looks[1].1;
    let mark = &looks[" mbp ".len()];
    let name = &looks[" mbp ".len() + MARK_COLS];
    assert_eq!((mark.0, name.0), ('🌐', '('));
    assert_eq!(host.strip_prefix("1;"), Some(mark.1.as_str()));
    assert_eq!(name.1, *host);

    let blank_after = text(&cells(five.2, ""));
    let blank = (1..=WIDEST).any(|columns| {
        let (local, ssh) = row(five, columns);
        local.has("(attic) ")
            && ssh.regions == local.regions
            && ssh.rows[0] == local.rows[0].replacen("(attic) ", &blank_after, 1)
    });
    assert!(blank);
}

/// The rules of the mark that need one certain width to tell them apart.
#[test]
fn over_ssh_tab_bar_mark_keeps_the_steady_tabs_and_gives_up_the_session_name_for_them() {
    let start = |input, layout, notch, columns| {
        let tabs = tabs(1, layout, layout);
        let mut pair = Pair::new("workstation", session(input), tabs, notch, 1);
        pair.draw(SSH, columns).rows[0].replace('\u{e0b0}', "|")
    };
    // With the session name after the mark, a tab would not fit here.
    assert_eq!(
        start(InputMode::Normal, None, Notch::None, 58),
        " workstation 🌐  | editor || server || logs || +2 → || + |"
    );
    // The session name fits in Locked mode, whose swap layout has no keys, but not in Normal mode.
    let locked = start(InputMode::Locked, Some("base"), Notch::None, 84);
    assert!(locked.starts_with(" workstation 🌐  |"), "{locked}");
    // Beside a notch neither the input mode nor the tabs decide what the names show.
    for input in [InputMode::Normal, InputMode::Locked] {
        for (columns, names) in [
            (102, " workstation 🌐  (yinz) "),
            (101, " workstation 🌐  "),
        ] {
            let row = start(input, Some("base"), Notch::Centered(1), columns);
            assert!(row.starts_with(names), "{row}");
            assert_eq!(row.contains(SESSION), names.contains(SESSION), "{row}");
        }
    }
}

/// A breadcrumb is a click target, so the mark does not take its place. The shortest label has just
/// the columns of the mark.
#[test]
fn over_ssh_tab_bar_mark_leaves_a_breadcrumb_and_replaces_the_shortest_label() {
    let mut empty = session(InputMode::Normal);
    empty.session_name = Some(SessionName::from(""));
    for (mode, name, kept) in [
        (nested(session(InputMode::Normal)), "(parent ▸ child)", true),
        (empty, "() ", false),
    ] {
        let mut pair = Pair::new("workstation", mode, tabs(1, None, None), Notch::None, 1);
        let same = (1..=WIDEST).any(|columns| {
            let (local, ssh) = (pair.draw(LOCAL, columns), pair.draw(SSH, columns));
            local.has(name) && ssh.raw == local.raw
        });
        assert_eq!(same, kept, "{name}");
    }
}

#[test]
fn over_ssh_mark_looks_like_the_host_name_without_its_weight() {
    for dim in [false, true] {
        let mut mode = session(InputMode::Normal);
        mode.session_dimmed = Some(dim);
        let mut pair = Pair::new("workstation", mode, tabs(1, None, None), Notch::None, 1);
        let raw = pair.draw(SSH, WIDEST).raw;
        let row = cells(&raw, "");
        let (host, mark) = (&row[1].1, &row[" workstation ".len()]);
        assert_eq!(mark.0, '🌐');
        let host = if dim {
            host.as_str()
        } else {
            host.strip_prefix("1;").unwrap()
        };
        assert_eq!(mark.1, host);
    }
}

#[test]
fn over_ssh_mark_goes_before_the_swap_layout() {
    for (notch, rows) in [
        (Notch::None, 1),
        (Notch::Centered(1), 1),
        (Notch::Centered(2), 2),
    ] {
        let mut pair = Pair::new(
            "workstation",
            session(InputMode::Normal),
            tabs(1, Some("vertical"), Some("vertical")),
            notch,
            rows,
        );
        let instead = (1..=WIDEST).any(|columns| {
            let local = pair.draw(LOCAL, columns);
            let ssh = pair.draw(SSH, columns);
            local.has(" VERTICAL ") && ssh.marked() && !ssh.has(" VERTICAL ")
        });
        // Beside a notch they are on different sides, so neither takes room from the other.
        assert_eq!(instead, matches!(notch, Notch::None), "{notch:?}");
        let ssh = pair.draw(SSH, WIDEST);
        assert!(ssh.marked() && ssh.has(" VERTICAL "), "{ssh:?}");
        assert!(pair.draw(LOCAL, WIDEST).has(" VERTICAL "));
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Passing {
    Hint,
    Scroll,
}

/// Checks that the mark stays with a hint or a scroll position. It comes with one only where a local
/// bar gets a session name with it, whose place it takes.
fn check_passing(passing: Passing, notch: Notch, rows: usize, groups: bool) {
    let notch_rows = notch.cutout(0).map_or(0, |cutout| cutout.rows);
    for (mode, tabs) in [
        (session(InputMode::Normal), tabs(1, None, None)),
        (
            session(InputMode::Normal),
            tabs(1, Some("base"), Some("vertical")),
        ),
        (
            nested(session(InputMode::Locked)),
            tabs(1, Some("base"), Some("base")),
        ),
    ] {
        let tabs = if groups { in_groups(tabs) } else { tabs };
        let mut pair = Pair::new("workstation", mode, tabs, notch, rows);
        let draw_all = |pair: &mut Pair, viewer: Actor| -> Vec<_> {
            (1..=WIDEST)
                .map(|columns| pair.draw(viewer.clone(), columns))
                .collect()
        };
        let before = draw_all(&mut pair, SSH);
        // Beside a notch only what fits the columns kept for the swap layout is shown.
        let hint = if notch_rows > 0 {
            "a hint of 13!"
        } else {
            "a hint of 24 columns now"
        };
        match passing {
            Passing::Hint => pair.bar.hint(hint.len(), hint),
            Passing::Scroll => {
                assert!(pair.send(SSH, Event::ActivePaneScroll(Some((12, 3456)))));
            },
        }
        let during = draw_all(&mut pair, SSH);
        let local = draw_all(&mut pair, LOCAL);
        let shown = match passing {
            Passing::Hint => hint,
            Passing::Scroll if notch_rows > 0 => "12/3456 ]",
            Passing::Scroll => "[ SCROLL 12/3456 ]",
        };
        assert!(during.iter().any(|frame| frame.has(shown)));
        for (columns, (before, during)) in (1..).zip(before.iter().zip(&during)) {
            let case = || {
                format!(
                    "{passing:?}, {}\n{:#?}\n{:#?}",
                    pair.describe(columns),
                    before.rows,
                    during.rows
                )
            };
            for row in &during.rows {
                assert!(row.chars().count() < columns.max(1), "{}", case());
            }
            assert!(during.breadcrumb || !before.breadcrumb, "{}", case());
            if !before.marked() {
                let with_name = || during.marked_for_session_of(&local[columns - 1]);
                assert!(!during.marked() || with_name(), "{}", case());
                continue;
            }
            assert!(during.marked(), "{}", case());
            for (before, during) in [
                (&before.tabs, &during.tabs),
                (&before.groups, &during.groups),
            ] {
                let kept = during.routes();
                for index in before.routes() {
                    assert!(kept.contains(&index), "{index}: {}", case());
                }
            }
        }
        match passing {
            Passing::Hint => assert!(pair.bar.timer()),
            Passing::Scroll => assert!(pair.send(SSH, Event::ActivePaneScroll(None))),
        }
        for (before, after) in before.iter().zip(draw_all(&mut pair, SSH)) {
            assert_eq!(after.raw, before.raw);
        }
    }
}

#[test]
fn over_ssh_mark_stays_while_a_hint_or_scroll_position_shows_in_plain_rows() {
    for passing in [Passing::Hint, Passing::Scroll] {
        check_passing(passing, Notch::None, 1, false);
        check_passing(passing, Notch::None, 2, true);
    }
}

#[test]
fn over_ssh_mark_stays_while_a_hint_shows_beside_a_notch() {
    check_passing(Passing::Hint, Notch::Centered(1), 1, false);
}

#[test]
fn over_ssh_mark_stays_while_a_hint_shows_with_groups_beside_a_notch() {
    check_passing(Passing::Hint, Notch::Centered(1), 2, true);
}

#[test]
fn over_ssh_mark_stays_while_a_hint_shows_beside_a_notch_of_two_rows() {
    check_passing(Passing::Hint, Notch::Centered(2), 2, false);
}

#[test]
fn over_ssh_mark_stays_while_a_hint_shows_with_groups_beside_a_notch_of_two_rows() {
    check_passing(Passing::Hint, Notch::Centered(2), 2, true);
}

#[test]
fn over_ssh_mark_stays_while_a_hint_shows_beside_a_notch_of_three_rows() {
    check_passing(Passing::Hint, Notch::Centered(3), 3, false);
}

#[test]
fn over_ssh_mark_stays_while_a_hint_shows_with_groups_beside_a_notch_of_three_rows() {
    check_passing(Passing::Hint, Notch::Centered(3), 3, true);
}

#[test]
fn over_ssh_mark_stays_while_a_scroll_position_shows_beside_a_notch() {
    check_passing(Passing::Scroll, Notch::Centered(1), 1, false);
}

#[test]
fn over_ssh_mark_stays_while_a_scroll_position_shows_with_groups_beside_a_notch() {
    check_passing(Passing::Scroll, Notch::Centered(1), 2, true);
}

#[test]
fn over_ssh_mark_stays_while_a_scroll_position_shows_beside_a_notch_of_two_rows() {
    check_passing(Passing::Scroll, Notch::Centered(2), 2, false);
}

#[test]
fn over_ssh_mark_stays_while_a_scroll_position_shows_with_groups_beside_a_notch_of_two_rows() {
    check_passing(Passing::Scroll, Notch::Centered(2), 2, true);
}

#[test]
fn over_ssh_mark_stays_while_a_scroll_position_shows_beside_a_notch_of_three_rows() {
    check_passing(Passing::Scroll, Notch::Centered(3), 3, false);
}

#[test]
fn over_ssh_mark_stays_while_a_scroll_position_shows_with_groups_beside_a_notch_of_three_rows() {
    check_passing(Passing::Scroll, Notch::Centered(3), 3, true);
}

#[test]
fn over_ssh_mark_stays_while_a_hint_or_scroll_position_shows_in_two_tall_rows() {
    for passing in [Passing::Hint, Passing::Scroll] {
        check_passing(passing, Notch::Tall(2), 2, false);
    }
}

#[test]
fn over_ssh_mark_stays_while_a_hint_or_scroll_position_shows_with_groups_in_three_tall_rows() {
    for passing in [Passing::Hint, Passing::Scroll] {
        check_passing(passing, Notch::Tall(3), 3, true);
    }
}

#[test]
fn over_ssh_shared_tab_bar_marks_each_viewer() {
    let mode = session(InputMode::Normal);
    let over = |over_ssh| ModeInfo {
        over_ssh,
        ..mode.clone()
    };
    let mut pair = Pair::new(
        "workstation",
        mode.clone(),
        tabs(1, None, None),
        Notch::None,
        1,
    );
    let mut today = Bar::on("workstation");
    today.event(Event::InitialKeybinds(swap_keybinds()));
    today.mode(&mode);
    today.tabs(&tabs(1, None, None));
    // Whichever update came last, and whoever was drawn last.
    for last in [LOCAL, SSH] {
        let over_ssh = Some(last == SSH);
        assert!(!pair.send(last, Event::ModeUpdate(over(over_ssh))));
        for order in [[LOCAL, SSH], [SSH, LOCAL]] {
            for viewer in order {
                let shown = pair.draw(viewer.clone(), 100);
                assert_eq!(shown.marked(), viewer == SSH);
                if viewer == LOCAL {
                    assert_eq!(shown.raw, today.raw(1, 100));
                }
            }
        }
    }

    // Each viewer's click reaches the tab in its own frame.
    for order in [[LOCAL, SSH], [SSH, LOCAL]] {
        let starts = order.map(|viewer| {
            let row = pair.draw(viewer.clone(), 100).rows.remove(0);
            (viewer, columns_of(&row, "logs").start)
        });
        assert_eq!(starts[0].1.abs_diff(starts[1].1), MARK_COLS);
        for (viewer, start) in starts {
            pair.bar.0.expect(switch(3), TypedReply::Unit(())).unwrap();
            pair.send(viewer, Event::Mouse(Mouse::LeftClick(0, start)));
        }
    }

    // An update that differs in nothing else asks for a new frame, once.
    for (over_ssh, marked) in [(Some(false), false), (Some(true), true), (None, false)] {
        assert!(pair.send(SSH, Event::ModeUpdate(over(over_ssh))));
        assert!(!pair.send(SSH, Event::ModeUpdate(over(over_ssh))));
        assert_eq!(pair.draw(SSH, 100).marked(), marked);
        assert!(!pair.draw(LOCAL, 100).marked());
    }

    // The mark belongs to an attachment, not to a client ID.
    assert!(pair.send(SSH, Event::ModeUpdate(over(Some(true)))));
    let recycled = Actor {
        generation: Some("00000000-0000-4000-8000-000000000001".into()),
        ..SSH
    };
    assert!(!pair.draw(recycled, 100).marked());
    pair.bar.retire(SSH);
    assert!(pair.bar.0.plugin().connections.is_empty());
    assert!(!pair.draw(SSH, 100).marked());
}

/// The mark tells the window from a local one, so a long host name gives way to it.
#[test]
fn over_ssh_mark_stays_beside_a_long_host_name_and_a_notch() {
    for (notch, rows) in [
        (Notch::Centered(1), 1),
        (Notch::Centered(2), 2),
        (Notch::Tall(2), 2),
    ] {
        for groups in [false, true] {
            let tabs = tabs(1, Some("base"), None);
            let tabs = if groups { in_groups(tabs) } else { tabs };
            let rows = if groups { rows.max(2) } else { rows };
            let mode = session(InputMode::Normal);
            let mut pair = Pair::new("build-01.example.org", mode, tabs, notch, rows);
            for columns in 72..=WIDEST {
                let ssh = pair.draw(SSH, columns);
                assert!(ssh.marked() && ssh.has(" b"), "{columns}: {ssh:#?}");
            }
        }
    }
}

/// Without a session name there are no columns that the mark could take instead.
#[test]
fn over_ssh_tab_bar_shortens_the_host_name_for_the_mark_beside_a_notch_without_a_session_name() {
    let mut hidden = session(InputMode::Normal);
    hidden.style.hide_session_name = true;
    let mut unnamed = session(InputMode::Normal);
    unnamed.session_name = None;
    for mode in [hidden, unnamed] {
        for height in 1..=3 {
            for groups in [false, true] {
                let mut tabs = tabs(1, None, None);
                if groups {
                    tabs = in_groups(tabs);
                }
                let rows = height.max(1 + usize::from(groups));
                let (mut whole, mut shortened) = (0, 0);
                // From the first of these columns on, a part of the host name fits before the mark.
                for start in 26..=60 {
                    let notch = Notch::From(start, height);
                    let mut pair =
                        Pair::new("workstation", mode.clone(), tabs.clone(), notch, rows);
                    let shown = pair.draw(SSH, start + NOTCH_WIDTH + 60);
                    assert!(shown.marked(), "{start}: {:#?}", shown.rows);
                    whole += usize::from(shown.has(" workstation 🌐  "));
                    shortened += usize::from(shown.has("… 🌐  "));
                }
                assert!(whole > 0 && shortened > 0);
            }
        }
    }
}

/// A frame without its tooltip, and where each row of the tooltip starts, with its text.
fn split_tooltip(raw: &str) -> (&str, Vec<(usize, usize, String)>) {
    let mut rows = vec![];
    let mut bar = raw;
    for (at, _) in raw.match_indices("\x1b[") {
        let Some((position, _)) = raw[at + 2..].split_once('H') else {
            break;
        };
        let Some((row, column)) = position.split_once(';') else {
            continue;
        };
        let (Ok(row), Ok(column)) = (row.parse::<usize>(), column.parse::<usize>()) else {
            continue;
        };
        if rows.is_empty() {
            bar = &raw[..at];
        }
        let after = &raw[at + "\x1b[".len() + position.len() + "H".len()..];
        let after = after.split("\x1b[0m").next().unwrap();
        rows.push((row - 1, column - 1, text(&cells(after, ""))));
    }
    (bar, rows)
}

fn connected(over_quic: Option<bool>, predictive_echo: Option<bool>, mode: ModeInfo) -> ModeInfo {
    ModeInfo {
        over_ssh: Some(true),
        over_quic,
        predictive_echo,
        ..mode
    }
}

#[test]
fn quic_stats_follow_a_hover_without_moving_the_tabs() {
    use yinz_plugin_sdk::types::tab_bar::BarLayout;

    let mut bar = Bar::with_plugin("mbp", TabBar::bundled());
    let mode = |quic, echo| connected(Some(quic), Some(echo), session(InputMode::Normal));
    bar.mode(&mode(true, true));
    let mut tabs = tabs(1, None, None);
    for tab in &mut tabs {
        tab.incarnation = Some(tab.position.get().to_string());
    }
    bar.tabs(&tabs);
    let draw = |bar: &mut Bar| {
        let mut bytes = bar.raw(1, 100).into_bytes();
        let layout = BarLayout::take(&mut bytes).unwrap();
        (layout, String::from_utf8(bytes).unwrap())
    };
    let sample = |rtt_us| {
        let stats = QuicStats {
            rtt_us,
            min_rtt_us: 31_100,
            sent_packets: 1000,
            lost_packets: 7,
        };
        Event::CustomMessage(
            QuicStats::MESSAGE.into(),
            serde_json::to_string(&stats).unwrap(),
        )
    };
    let (layout, plain) = draw(&mut bar);
    assert!(!layout.quic_tooltip);
    assert!(!bar.event(sample(42_000)));
    assert!(bar.hover((0, 5)));
    let (requested, waiting) = draw(&mut bar);
    assert!(requested.quic_tooltip);
    assert_eq!(
        split_tooltip(&waiting).1[0].2,
        " QUIC · echo prediction on "
    );
    assert!(bar.event(sample(42_000)));
    assert!(!bar.event(sample(42_000)));
    let (current, shown) = draw(&mut bar);
    assert_eq!(current, requested);
    let (below, tooltip) = split_tooltip(&shown);
    assert_eq!(below, plain);
    assert_eq!(
        tooltip[0].2,
        " QUIC · RTT 42 ms (min 31 ms) · loss 0.7% (7/1000) · echo prediction on "
    );
    assert!(!bar.event(Event::CustomMessage(QuicStats::MESSAGE.into(), "{}".into())));
    // The left of this cutout has room for RTT, the loss rate and a short prediction label.
    let mut narrow = mode(true, true);
    narrow.top_cutout = Notch::Centered(1).cutout(110);
    bar.mode(&narrow);
    let mut bytes = bar.raw(1, 110).into_bytes();
    assert!(BarLayout::take(&mut bytes).unwrap().quic_tooltip);
    let raw = String::from_utf8(bytes).unwrap();
    let (_, start, text) = &split_tooltip(&raw).1[0];
    assert_eq!(text, " QUIC · RTT 42 ms · loss 0.7% · echo on ");
    assert!(start + text.chars().count() <= narrow.top_cutout.unwrap().start);
    assert!(bar.event(sample(88_800)));
    assert!(bar.mode(&mode(true, false)));
    let text = &split_tooltip(&draw(&mut bar).1).1[0].2;
    assert!(
        text.contains("RTT 89 ms") && text.contains("echo prediction off"),
        "{text}"
    );
    assert!(bar.hover((0, usize::from(u16::MAX))));
    assert_eq!(draw(&mut bar), (layout, plain));
    assert!(!bar.event(sample(99_000)), "late sample");
    assert!(bar.hover((0, 5)));
    assert_eq!(
        split_tooltip(&draw(&mut bar).1).1[0].2,
        " QUIC · echo prediction off "
    );
    assert!(bar.event(sample(50_000)));
    assert!(bar.mode(&mode(false, false)));
    let (layout, ssh) = draw(&mut bar);
    assert!(!layout.quic_tooltip);
    assert_eq!(
        split_tooltip(&ssh).1[0].2,
        " SSH only · echo prediction off "
    );
    assert!(!bar.event(sample(99_000)));
}

#[test]
fn quic_stats_fit_the_viewers_side_of_a_shared_tab_bar() {
    let mut bar = Bar::with_plugin("mbp", TabBar::bundled());
    let plain = connected(Some(true), Some(true), session(InputMode::Normal));
    let mut notched = plain.clone();
    notched.top_cutout = Some(CutoutColumns {
        start: 45,
        end: 55,
        rows: 1,
    });
    bar.mode(&notched);
    bar.tabs(&[tab(0, "a", true)]);
    let below = bar.raw(1, 100);
    bar.0
        .update(OTHER, Event::ModeUpdate(plain.clone()))
        .unwrap();
    assert!(bar.hover((0, 5)));
    let waiting = bar.raw(1, 100);
    assert_eq!(
        split_tooltip(&waiting).1[0].2,
        " QUIC · echo prediction on "
    );
    let stats = QuicStats {
        rtt_us: 101_800,
        min_rtt_us: 500,
        sent_packets: 3000,
        lost_packets: 1,
    };
    assert!(bar.event(Event::CustomMessage(
        QuicStats::MESSAGE.into(),
        serde_json::to_string(&stats).unwrap(),
    )));
    let frame = bar.raw(1, 100);
    let (base, tooltip) = split_tooltip(&frame);
    assert_eq!(base, below);
    assert_eq!(
        tooltip,
        [(0, 3, " QUIC · RTT 102 ms · loss <0.1% · echo on ".into())]
    );

    assert!(bar.mode(&plain));
    bar.0.update(OTHER, Event::ModeUpdate(notched)).unwrap();
    // The tab bar reserves the last column.
    for (cols, expected) in [
        (28, " QUIC RTT 102 ms · echo on "),
        (29, " QUIC RTT 102 ms · echo on "),
        (30, " QUIC · RTT 102 ms · echo on "),
        (
            64,
            " QUIC · RTT 102 ms (min <1 ms) · loss <0.1% (1/3000) · echo on ",
        ),
        (
            100,
            " QUIC · RTT 102 ms (min <1 ms) · loss <0.1% (1/3000) · echo prediction on ",
        ),
    ] {
        let frame = bar.raw(1, cols);
        assert_eq!(split_tooltip(&frame).1[0].2, expected, "{cols}");
    }
}

#[test]
fn ssh_mark_says_how_the_client_is_connected_under_the_pointer() {
    for (over_quic, predictive_echo, said) in [
        (Some(false), Some(false), " SSH only · echo prediction off "),
        (Some(false), Some(true), " SSH only · echo prediction on "),
        (Some(true), Some(false), " QUIC · echo prediction off "),
        (Some(true), Some(true), " QUIC · echo prediction on "),
        // An older client says only that it is over SSH.
        (None, None, " SSH "),
    ] {
        for arrow_fonts in [false, true] {
            let mut mode = connected(over_quic, predictive_echo, session(InputMode::Normal));
            mode.capabilities.arrow_fonts = arrow_fonts;
            let mut bar = Bar::on("mbp");
            bar.mode(&mode);
            bar.tabs(&tabs(1, None, None));
            let plain = bar.raw(1, 120);
            let regions = bar.regions().to_vec();
            assert_eq!(split_tooltip(&plain), (plain.as_str(), vec![]));
            assert_eq!(bar.at(Target::Connection), (0, 5..8));
            for (column, changed) in [(5, true), (6, false), (7, false)] {
                assert_eq!(bar.hover((0, column)), changed);
                let raw = bar.raw(1, 120);
                assert_eq!(
                    split_tooltip(&raw),
                    (plain.as_str(), vec![(0, 8, said.into())])
                );
                assert_eq!(bar.regions(), regions, "nothing under it moves");
            }
            bar.click_does_nothing((0, 6));
            // The pointer goes to a tab, or leaves the bar.
            for leave in [bar.start(Target::Tab(2)), (0, usize::from(u16::MAX))] {
                assert!(bar.hover(leave));
                assert_eq!(split_tooltip(&bar.raw(1, 120)).1, []);
                assert!(bar.hover((0, 5)));
                assert_eq!(split_tooltip(&bar.raw(1, 120)).1.len(), 1);
            }
        }
    }
}

/// The connection can change under the pointer.
#[test]
fn ssh_mark_tooltip_follows_the_connection() {
    let mode = |echo| connected(Some(true), Some(echo), session(InputMode::Normal));
    let mut bar = Bar::on("mbp");
    bar.mode(&mode(false));
    bar.tabs(&tabs(1, None, None));
    bar.raw(1, 120);
    bar.hover((0, 5));
    for echo in [true, false] {
        assert!(bar.event(Event::ModeUpdate(mode(echo))));
        assert!(!bar.event(Event::ModeUpdate(mode(echo))));
        let raw = bar.raw(1, 120);
        let said = if echo {
            "prediction on"
        } else {
            "prediction off"
        };
        assert!(split_tooltip(&raw).1[0].2.contains(said), "{raw}");
    }
    // A local connection has no mark and no tooltip.
    assert!(bar.event(Event::ModeUpdate(session(InputMode::Normal))));
    assert_eq!(split_tooltip(&bar.raw(1, 120)).1, []);
}

/// The tooltip stays on the mark's side of a notch, takes all of its rows and never reaches past the
/// bar, wherever the mark is.
#[test]
fn ssh_mark_tooltip_fits_every_bar() {
    let said = " SSH only · echo prediction off ";
    let (mut whole, mut shortened) = (0, 0);
    for (notch, rows, groups) in [
        (Notch::None, 1, false),
        (Notch::None, 2, true),
        (Notch::Centered(1), 1, false),
        (Notch::Centered(1), 2, true),
        (Notch::Centered(2), 2, false),
        (Notch::Centered(3), 3, true),
        (Notch::Tall(2), 2, false),
    ] {
        for name in ["yinz", "fantastic-lizard"] {
            for columns in 1..=WIDEST {
                let mut mode = connected(Some(false), Some(false), session(InputMode::Normal));
                mode.session_name = Some(SessionName::from(name));
                mode.top_cutout = notch.cutout(columns);
                let mut bar = Bar::on("workstation");
                bar.mode(&mode);
                let tabs = tabs(1, Some("base"), None);
                bar.tabs(&if groups { in_groups(tabs) } else { tabs });
                let plain = bar.raw(rows, columns);
                if !bar.drawn(Target::Connection) {
                    continue;
                }
                let at = bar.start(Target::Connection);
                assert!(bar.hover(at));
                let raw = bar.raw(rows, columns);
                let (below, tooltip) = split_tooltip(&raw);
                let case = format!("{notch:?}, {columns} columns: {tooltip:?}");
                assert_eq!(below, plain, "{case}");
                let height = notch.cutout(columns).map_or(1, |cutout| cutout.rows);
                assert_eq!(tooltip.len(), height, "{case}");
                let limit = match notch.cutout(columns) {
                    Some(cutout) if !cutout.hides_nothing() => cutout.start,
                    _ => columns - 1,
                };
                for (index, (row, start, text)) in tooltip.iter().enumerate() {
                    assert_eq!((*row, *start), (index, tooltip[0].1), "{case}");
                    assert!(start + text.chars().count() <= limit, "{case}");
                    assert_eq!(text.trim().is_empty(), index != (height - 1) / 2, "{case}");
                }
                let text = &tooltip[(height - 1) / 2].2;
                if text == said {
                    whole += 1;
                } else {
                    assert!(
                        text.ends_with('…') && limit < said.chars().count(),
                        "{case}"
                    );
                    shortened += 1;
                }
            }
        }
    }
    assert!(whole > 0 && shortened > 0, "{whole} {shortened}");
}

#[test]
fn ssh_mark_tooltip_is_only_for_the_client_that_points_at_it() {
    let mode = session(InputMode::Normal);
    let mut pair = Pair::new("workstation", mode, tabs(1, None, None), Notch::None, 1);
    let shown = pair.draw(SSH, 100);
    let column = shown.mark[0].columns.start;
    let local = pair.draw(LOCAL, 100);
    assert!(pair.send(SSH, Event::Mouse(Mouse::Hover(0, column))));
    let raw = frame_for(&mut pair.bar, SSH, 1, 100);
    let (below, tooltip) = split_tooltip(&raw);
    assert_eq!((below, tooltip.len()), (shown.raw.as_str(), 1));
    assert_eq!(pair.draw(LOCAL, 100).raw, local.raw);
    pair.bar.retire(SSH);
    assert_eq!(pair.draw(LOCAL, 100).raw, local.raw);
}

/// Another client's pointer and a change of the tabs leave the tooltip alone. It goes when the
/// pointer of its own client does.
#[test]
fn ssh_mark_tooltip_stays_until_the_pointer_of_its_client_leaves() {
    let mode = session(InputMode::Normal);
    let mut pair = Pair::new("workstation", mode, tabs(1, None, None), Notch::None, 1);
    let column = pair.draw(SSH, 100).mark[0].columns.start;
    pair.draw(LOCAL, 100);
    let hover = |column| Event::Mouse(Mouse::Hover(0, column));
    let shown = |pair: &mut Pair| {
        let raw = frame_for(&mut pair.bar, SSH, 1, 100);
        !split_tooltip(&raw).1.is_empty()
    };
    let away = usize::from(u16::MAX);
    assert!(pair.send(SSH, hover(column)));
    for other in [50, column, away] {
        pair.send(LOCAL, hover(other));
        assert!(shown(&mut pair), "{other}");
    }
    let mut more = tabs(2, None, None);
    more.pop();
    assert!(pair.send(SSH, Event::TabUpdate(more)));
    assert!(shown(&mut pair));
    assert!(pair.send(SSH, hover(away)));
    assert!(!shown(&mut pair));
}
