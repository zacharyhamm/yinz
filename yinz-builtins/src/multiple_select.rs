//! The pane-group overlay: acts on the panes one client has marked.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};
use yinz_plugin_sdk::{
    types::{
        data::{
            BareKey, EventType, KeyModifier, KeyWithModifier, ModeInfo, PaneId, PaneManifest,
            TabInfo,
        },
        geometry::{FloatingPaneCoordinates, PercentOrFixed::Fixed},
        input::actions::Action,
        internal_ids::{ClientId, PluginId, TabPosition},
        units::FractionalSeconds,
    },
    ui::{
        serialize_ribbon_with_coordinates, serialize_text_with_coordinates,
        text::truncate_with_ellipsis, Text,
    },
    Capabilities, Event, Host, Plugin, PluginCommand,
};

use crate::{bar_hints::mode_bindings, common_ui::group_keys};

const HIGHLIGHT_THRESHOLD: Duration = Duration::from_millis(400);
/// Columns a ribbon adds around its text: an arrow and a space on each side.
const RIBBON_DECORATION: usize = 4;
const HEADER: &str = "<ESC> - cancel, <TAB> - move";
const SHORTCUTS: [&str; 3] = [
    "<b> - break out, <s> - stack, <c> - close",
    "<l> - break left, <r> - break right",
    "<e> - embed, <f> - float",
];
const OTHER_CLIENT: &str = "PANES SELECTED FOR OTHER CLIENT";
const CLOSE_HINT: &str = "<ESC> - close";

pub struct MultipleSelect {
    clock: Box<dyn Fn() -> Instant>,
    plugin_id: PluginId,
    client_id: ClientId,
    own_tab: Option<usize>,
    total_tabs: usize,
    /// This client's marked panes, in the order they were marked.
    grouped: Vec<PaneId>,
    all_groups: BTreeMap<ClientId, Vec<PaneId>>,
    mode: ModeInfo,
    closing: bool,
    highlighted_at: Option<Instant>,
    /// The widest content drawn at this size, so a mode change does not shift the text.
    baseline_width: usize,
    size: (usize, usize),
    display_area: (usize, usize),
    /// Whether the next move returns the overlay to the left side.
    alternate: bool,
}

impl Default for MultipleSelect {
    fn default() -> Self {
        Self::with_clock(Instant::now)
    }
}

impl MultipleSelect {
    pub fn with_clock(clock: impl Fn() -> Instant + 'static) -> Self {
        Self {
            clock: Box::new(clock),
            plugin_id: PluginId::new(0),
            client_id: ClientId::new(0),
            own_tab: None,
            total_tabs: 0,
            grouped: vec![],
            all_groups: BTreeMap::new(),
            mode: ModeInfo::default(),
            closing: false,
            highlighted_at: None,
            baseline_width: 0,
            size: (0, 0),
            display_area: (0, 0),
            alternate: false,
        }
    }

    fn own_pane(&self) -> PaneId {
        PaneId::Plugin(self.plugin_id)
    }

    fn close(&mut self, host: &mut Host<'_>) {
        // Events may already be queued while the host closes the pane.
        self.closing = true;
        // The pane can disappear before unload releases the keyboard.
        send(host, PluginCommand::ClearKeyPressesIntercepts);
        send(host, PluginCommand::CloseSelf);
    }

    fn ungroup(&self, host: &mut Host<'_>) -> bool {
        let panes = self.all_groups.values().flatten().copied().collect();
        send(
            host,
            PluginCommand::GroupAndUngroupPanes(vec![], panes, true),
        )
    }

    fn threshold_elapsed(&self) -> bool {
        self.highlighted_at
            .is_none_or(|at| (self.clock)().saturating_duration_since(at) >= HIGHLIGHT_THRESHOLD)
    }

    fn panes_changed(&mut self, manifest: PaneManifest, host: &mut Host<'_>) {
        let tabs: BTreeMap<_, _> = manifest.panes.into_iter().collect();
        let mut own_group = vec![];
        self.all_groups.clear();
        self.own_tab = None;
        self.total_tabs = tabs.len();
        for (tab, panes) in tabs {
            for pane in panes {
                for client in pane.index_in_pane_group.keys() {
                    self.all_groups.entry(*client).or_default().push(pane.id);
                }
                if let Some(index) = pane.index_in_pane_group.get(&self.client_id) {
                    own_group.push((*index, pane.id));
                }
                if pane.id == self.own_pane() {
                    self.own_tab = Some(tab.get());
                }
            }
        }
        if self.all_groups.is_empty() {
            self.close(host);
        }
        own_group.sort_by_key(|(index, _)| *index);
        let previous = self.grouped.len();
        self.grouped = own_group.into_iter().map(|(_, id)| id).collect();
        if previous == self.grouped.len() {
            return;
        }
        send(
            host,
            PluginCommand::RenamePluginPane(self.plugin_id, "Multiple Pane Select".into()),
        );
        if previous > 0 && !self.grouped.is_empty() && self.threshold_elapsed() {
            self.highlighted_at = Some((self.clock)());
            send(
                host,
                PluginCommand::HighlightAndUnhighlightPanes(vec![self.own_pane()], vec![]),
            );
            send(
                host,
                PluginCommand::SetTimeout(FractionalSeconds::new(
                    HIGHLIGHT_THRESHOLD.as_secs_f64(),
                )),
            );
        }
    }

    fn tabs_changed(&mut self, tabs: &[TabInfo]) {
        if let Some(tab) = tabs.iter().find(|tab| tab.active) {
            self.display_area = (tab.display_area_rows.get(), tab.display_area_columns.get());
        }
    }

    fn key_pressed(&mut self, key: &KeyWithModifier, host: &mut Host<'_>) {
        if !key.key_modifiers.is_empty() {
            return;
        }
        // The overlay can open before our first pane update, or stay up for another client.
        // Sending an empty action can still close the overlay and ungroup their panes.
        if self.grouped.is_empty() && !matches!(key.bare_key, BareKey::Esc | BareKey::Tab) {
            return;
        }
        let panes = || self.grouped.clone();
        let new_tab = || PluginCommand::BreakPanesToNewTab(panes(), None, true);
        let (action, ungroup) = match key.bare_key {
            BareKey::Char('b') => (new_tab(), true),
            BareKey::Char('s') => (PluginCommand::StackPanes(panes()), true),
            BareKey::Char('f') => (PluginCommand::FloatMultiplePanes(panes()), true),
            BareKey::Char('e') => (PluginCommand::EmbedMultiplePanes(panes()), true),
            BareKey::Char('c') => (PluginCommand::CloseMultiplePanes(panes()), false),
            BareKey::Char(side @ ('l' | 'r')) => {
                let Some(own_tab) = self.own_tab else { return };
                let target = if side == 'l' {
                    own_tab.checked_sub(1)
                } else {
                    Some(own_tab + 1)
                };
                let action = match target.filter(|target| *target < self.total_tabs) {
                    Some(target) => PluginCommand::BreakPanesToTabWithIndex(
                        panes(),
                        TabPosition::new(target),
                        true,
                    ),
                    None => new_tab(),
                };
                (action, false)
            },
            BareKey::Esc => {
                if self.ungroup(host) {
                    self.close(host);
                }
                return;
            },
            BareKey::Tab => {
                self.move_overlay(host);
                return;
            },
            _ => return,
        };
        // A refused action leaves the overlay and its group in place for another try.
        if send(host, action) {
            self.close(host);
            if ungroup {
                self.ungroup(host);
            }
        }
    }

    fn move_overlay(&mut self, host: &mut Host<'_>) {
        let (rows, columns) = self.display_area;
        let width = ((columns as f64 * 0.3) as usize).max(48);
        let height = ((rows as f64 * 0.3) as usize).max(10);
        let x = if self.alternate {
            2
        } else {
            columns.saturating_sub(width + 2)
        };
        let placement = FloatingPaneCoordinates {
            x: Some(Fixed(x)),
            y: Some(Fixed(rows.saturating_sub(height + 2))),
            width: Some(Fixed(width)),
            height: Some(Fixed(height)),
            pinned: Some(true),
            borderless: Some(false),
        };
        let command =
            PluginCommand::ChangeFloatingPanesCoordinates(vec![(self.own_pane(), placement)]);
        if send(host, command) {
            self.alternate = !self.alternate;
        }
    }

    fn group_title(&self) -> String {
        let count = self.grouped.len();
        let plural = if count == 1 { "" } else { "S" };
        format!("GROUP ACTIONS ({count} SELECTED PANE{plural})")
    }

    fn controls(&self) -> Controls {
        let bindings = mode_bindings(&self.mode, self.mode.mode);
        let key_for = |action: Action| {
            bindings
                .iter()
                .find(|(_, actions)| actions.first() == Some(&action))
                .map(|(key, _)| key.clone())
        };
        let toggle = key_for(Action::TogglePaneInGroup);
        let follow = key_for(Action::ToggleGroupMarking);
        let keys: Vec<_> = toggle.iter().chain(&follow).cloned().collect();
        let group = group_keys(&keys);
        let mut labels = group.labels.into_iter();
        let mut control = |key: Option<KeyWithModifier>, action| {
            key.and_then(|_| labels.next()).map(|key| Control {
                text: format!("<{key}> {action}"),
                key,
            })
        };
        Controls {
            modifiers: modifier_prefix(&group.common_modifiers),
            toggle: control(toggle, "Toggle"),
            follow: control(follow, "Follow Focus"),
        }
    }

    fn content_width(&self) -> usize {
        let controls = self.controls();
        let ribbons: usize = [&controls.toggle, &controls.follow]
            .into_iter()
            .flatten()
            .map(|control| control.text.chars().count() + RIBBON_DECORATION)
            .sum();
        SHORTCUTS
            .iter()
            .chain([&HEADER, &self.group_title().as_str()])
            .map(|line| line.chars().count())
            .chain([controls.modifiers.chars().count() + ribbons])
            .max()
            .unwrap_or(0)
    }

    fn render_group(&mut self, frame: &mut Frame) {
        self.baseline_width = self.baseline_width.max(self.content_width());
        let x = frame.columns.saturating_sub(self.baseline_width) / 2;
        let y = frame.rows.saturating_sub(8) / 2;
        frame.text(x, y, HEADER, 3, bracketed(HEADER));
        let title = self.group_title();
        frame.text(x, y + 2, &title, 2, everything(&title));
        for (row, line) in (y + 3..).zip(SHORTCUTS) {
            frame.text(x, row, line, 3, bracketed(line));
        }
        let y = y + 7;
        let controls = self.controls();
        frame.text(
            x,
            y,
            &controls.modifiers,
            0,
            everything(&controls.modifiers),
        );
        let mut x = x + controls.modifiers.chars().count();
        if let Some(toggle) = &controls.toggle {
            frame.ribbon(x, y, toggle, false);
            // Byte length keeps the original gap after keys such as arrows.
            x += toggle.text.len() + RIBBON_DECORATION;
        }
        if let Some(follow) = &controls.follow {
            let following = self.mode.currently_marking_pane_group == Some(true);
            frame.ribbon(x, y, follow, following);
        }
    }
}

impl Plugin for MultipleSelect {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };

    fn pane(_: &BTreeMap<String, String>) -> bool {
        true
    }

    fn load(&mut self, _: BTreeMap<String, String>, host: &mut Host<'_>) {
        self.plugin_id = PluginId::new(host.context().plugin.id);
        self.client_id = ClientId::new(host.actor().id);
        for command in [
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
        ] {
            send(host, command);
        }
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        if self.closing {
            return false;
        }
        send(host, PluginCommand::InterceptKeyPresses);
        match event {
            Event::ModeUpdate(mode) if mode != self.mode => {
                self.mode = mode;
                self.baseline_width = self.baseline_width.max(self.content_width());
                return true;
            },
            Event::PaneUpdate(manifest) => {
                self.panes_changed(manifest, host);
                return true;
            },
            Event::TabUpdate(tabs) => self.tabs_changed(&tabs),
            Event::InterceptedKeyPress(key) => self.key_pressed(&key, host),
            Event::Timer(_) if self.threshold_elapsed() => {
                send(
                    host,
                    PluginCommand::HighlightAndUnhighlightPanes(vec![], vec![self.own_pane()]),
                );
            },
            _ => {},
        }
        false
    }

    fn render(&mut self, rows: usize, columns: usize, _: &mut Host<'_>) -> String {
        if self.size != (rows, columns) {
            self.size = (rows, columns);
            self.baseline_width = 0;
        }
        let mut frame = Frame {
            rows,
            columns,
            output: String::new(),
        };
        if self.grouped.is_empty() {
            let centered = |line: &str| columns.saturating_sub(line.chars().count()) / 2;
            let (x, y) = (centered(OTHER_CLIENT), rows / 2);
            frame.text(x, y, OTHER_CLIENT, 2, everything(OTHER_CLIENT));
            let x = centered(CLOSE_HINT);
            frame.text(x, y + 2, CLOSE_HINT, 3, bracketed(CLOSE_HINT));
        } else {
            self.render_group(&mut frame);
        }
        frame.output
    }
}

/// Send a command, log a refusal, and report whether the host accepted it.
fn send(host: &mut Host<'_>, command: PluginCommand) -> bool {
    match host.command(command) {
        Ok(_) => true,
        Err(error) => {
            host.log(&error.to_string());
            false
        },
    }
}

struct Controls {
    modifiers: String,
    toggle: Option<Control>,
    follow: Option<Control>,
}

struct Control {
    text: String,
    key: String,
}

/// Serialized components. Labels are clipped at the pane's edge instead of wrapping.
struct Frame {
    rows: usize,
    columns: usize,
    output: String,
}

impl Frame {
    fn clip(
        &self,
        (x, y): (usize, usize),
        decoration: usize,
        label: &str,
        level: usize,
        highlighted: BTreeSet<usize>,
    ) -> Option<Text> {
        let room = self.columns.saturating_sub(x + decoration);
        let clipped = truncate_with_ellipsis(label, room, "");
        if y >= self.rows || clipped.is_empty() {
            return None;
        }
        let visible = clipped.chars().count();
        let indices = highlighted.range(..visible).copied().collect();
        Some(Text::new(clipped).color_indices(level, indices))
    }

    fn text(
        &mut self,
        x: usize,
        y: usize,
        label: &str,
        level: usize,
        highlighted: BTreeSet<usize>,
    ) {
        if let Some(text) = self.clip((x, y), 0, label, level, highlighted) {
            self.output
                .push_str(&serialize_text_with_coordinates(&text, x, y, None, None));
        }
    }

    fn ribbon(&mut self, x: usize, y: usize, control: &Control, selected: bool) {
        let key = occurrences(&control.text, &control.key);
        let Some(mut text) = self.clip((x, y), RIBBON_DECORATION, &control.text, 0, key) else {
            return;
        };
        if selected {
            text = text.selected();
        }
        self.output
            .push_str(&serialize_ribbon_with_coordinates(&text, x, y, None, None));
    }
}

fn modifier_prefix(modifiers: &[KeyModifier]) -> String {
    if modifiers.is_empty() {
        return String::new();
    }
    let names: Vec<_> = modifiers.iter().map(ToString::to_string).collect();
    format!("{} + ", names.join(" "))
}

fn everything(text: &str) -> BTreeSet<usize> {
    (0..text.chars().count()).collect()
}

/// Character indices of every `<key>` token, with its brackets.
fn bracketed(text: &str) -> BTreeSet<usize> {
    let mut inside = false;
    text.chars()
        .enumerate()
        .filter_map(|(index, character)| {
            let highlighted = inside || character == '<';
            inside = highlighted && character != '>';
            highlighted.then_some(index)
        })
        .collect()
}

/// Character indices of every occurrence of `key`.
fn occurrences(text: &str, key: &str) -> BTreeSet<usize> {
    let count = key.chars().count();
    text.match_indices(key)
        .flat_map(|(byte, _)| {
            let start = text[..byte].chars().count();
            start..start + count
        })
        .collect()
}

#[cfg(test)]
#[path = "unit/multiple_select.rs"]
mod tests;
