use crate::emulation::{screen_buffer::ScreenBuffer, terminal::TerminalState};
use serde::{Deserialize, Serialize};
use yinz_types::structured_render::{PaneAssociation, PaneRect};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub anchor: (usize, usize),
    pub head: (usize, usize),
}

impl Selection {
    pub fn at(row: usize, col: usize) -> Self {
        Self {
            anchor: (row, col),
            head: (row, col),
        }
    }

    pub fn extended_to(self, row: usize, col: usize) -> Self {
        Self {
            head: (row, col),
            ..self
        }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    fn ordered(&self) -> ((usize, usize), (usize, usize)) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    pub fn rows(&self) -> std::ops::RangeInclusive<usize> {
        let (start, end) = self.ordered();
        start.0..=end.0
    }

    pub fn covers(&self, row: usize, col: usize) -> bool {
        if self.is_empty() {
            return false;
        }
        let (start, end) = self.ordered();
        (start..=end).contains(&(row, col))
    }

    pub fn text(&self, buffer: &ScreenBuffer) -> String {
        if self.is_empty() {
            return String::new();
        }
        let size = buffer.size();
        let (start, end) = self.ordered();
        let last_row = end.0.min(size.rows.saturating_sub(1));
        let mut lines = Vec::new();
        for row in start.0..=last_row {
            let first = if row == start.0 { start.1 } else { 0 };
            let last = if row == end.0 {
                end.1.min(size.cols - 1)
            } else {
                size.cols - 1
            };
            let mut line = String::new();
            let mut col = first;
            if col < size.cols {
                col = buffer.unit_span(row, col).start;
            }
            while col <= last && col < size.cols {
                let span = buffer.unit_span(row, col);
                line.push_str(&buffer.unit_text(row, span));
                col = span.end.max(col + 1);
            }
            lines.push(line.trim_end().to_owned());
        }
        lines.join("\n")
    }
}

/// Local selection ownership across asynchronous server resize repaints.
/// The wire format has no stable line identity or soft-wrap metadata. Copy keeps
/// its original bytes; highlights move only on a unique, unit-aligned match.
#[derive(Default)]
pub(crate) struct LocalSelection {
    range: Option<Selection>,
    captured: Option<CapturedSelection>,
    pending: Option<(usize, usize)>,
    finalized: Option<FinalizedSelection>,
}

/// Selection text and neighboring display units. Pane identity comes from the exact frame
/// that finalized the drag and the coordinator's adopted terminal map.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MigrationSelection {
    pub source: PaneAssociation,
    pub destination: yinz_types::internal_ids::TerminalId,
    pattern: Vec<String>,
    before: usize,
    selected: usize,
    reverse: bool,
}

struct FinalizedSelection {
    source: PaneAssociation,
    rect: PaneRect,
    capture: CapturedSelection,
}

impl MigrationSelection {
    const MAX_UNITS: usize = 2048;
    const MAX_BYTES: usize = 64 * 1024;

    pub fn valid(&self) -> bool {
        PaneAssociation::valid_supervisor(&self.source.supervisor)
            && !self.pattern.is_empty()
            && self.pattern.len() <= Self::MAX_UNITS
            && self.selected > 0
            && self
                .before
                .checked_add(self.selected)
                .is_some_and(|end| end <= self.pattern.len())
            && self.pattern.iter().all(|unit| !unit.is_empty())
            && serde_json::to_vec(self).is_ok_and(|bytes| bytes.len() <= Self::MAX_BYTES)
    }
}

struct CapturedSelection {
    text: String,
    pattern: Vec<String>,
    before: usize,
    selected: usize,
    reverse: bool,
    /// The scene's panes without its popups, which come and go (toasts, menus) without
    /// moving any pane. `pane_index` indexes this list.
    panes: Vec<yinz_types::structured_render::PaneRect>,
    pane_index: Option<usize>,
    mappable: bool,
    location: Option<VerifiedLocation>,
}

// Coordinates only: the immutable capture owns the corresponding unit strings.
// Ordinary output validates this bounded support instead of searching the viewport.
struct VerifiedLocation {
    units: Vec<Selection>,
    panes: Vec<yinz_types::structured_render::PaneRect>,
}

/// The geometry's panes without screen popups: the topology a selection maps across.
fn scene_panes(
    state: &crate::emulation::terminal::TerminalState,
) -> impl Iterator<Item = &yinz_types::structured_render::PaneRect> {
    state.geometry().panes.iter().filter(|pane| !pane.popup())
}

#[derive(Clone, Copy)]
struct Region {
    row: usize,
    col: usize,
    rows: usize,
    cols: usize,
}

impl Region {
    fn of(
        state: &crate::emulation::terminal::TerminalState,
        pane_index: Option<usize>,
    ) -> Option<Self> {
        let size = state.size();
        let region = if let Some(index) = pane_index {
            let pane = scene_panes(state).nth(index)?;
            if pane.plugin_ui() || pane.popup() || pane.floating() || pane.under_floating() {
                return None;
            }
            Self {
                row: pane.content_y() as usize,
                col: pane.content_x() as usize,
                rows: pane.content_rows() as usize,
                cols: pane.content_cols() as usize,
            }
        } else {
            if !state.geometry().panes.is_empty() {
                return None;
            }
            Self {
                row: 0,
                col: 0,
                rows: size.rows,
                cols: size.cols,
            }
        };
        if region.rows == 0
            || region.cols == 0
            || region.row + region.rows > size.rows
            || region.col + region.cols > size.cols
        {
            return None;
        }
        for row in region.row..region.row + region.rows {
            if state.screen().unit_span(row, region.col).start != region.col
                || state
                    .screen()
                    .unit_span(row, region.col + region.cols - 1)
                    .end
                    != region.col + region.cols
            {
                return None;
            }
        }
        Some(region)
    }

    fn contains(self, point: (usize, usize)) -> bool {
        (self.row..self.row + self.rows).contains(&point.0)
            && (self.col..self.col + self.cols).contains(&point.1)
    }

    fn units(self, buffer: &ScreenBuffer) -> impl Iterator<Item = (String, Selection)> + '_ {
        let (mut row, mut col) = (self.row, self.col);
        std::iter::from_fn(move || {
            if row >= self.row + self.rows {
                return None;
            }
            let span = buffer.unit_span(row, col);
            // Units cut by a pane boundary cannot prove a mapping.
            if span.start < self.col || span.end > self.col + self.cols {
                return None;
            }
            let unit = (
                buffer.unit_text(row, span),
                Selection::at(row, span.start).extended_to(row, span.end - 1),
            );
            col = span.end;
            if col == self.col + self.cols {
                row += 1;
                col = self.col;
            }
            Some(unit)
        })
    }
}

impl LocalSelection {
    pub(crate) fn range(&self) -> Option<Selection> {
        self.range
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn start(&mut self, row: usize, col: usize) {
        self.clear();
        self.range = Some(Selection::at(row, col));
    }

    pub(crate) fn extend(&mut self, row: usize, col: usize) {
        // Pointer motion after a resize must not revive an invalid old anchor.
        if self.captured.is_none() {
            self.range = self.range.map(|range| range.extended_to(row, col));
        }
    }

    pub(crate) fn finalize_migration_selection(&mut self, state: &TerminalState) {
        self.finalized = None;
        let Some(range) = self.range.filter(|range| !range.is_empty()) else {
            return;
        };
        let (start, end) = range.ordered();
        let cols = state.size().cols;
        let cells = (end.0 - start.0) * cols + end.1 - start.1 + 1;
        // Even if every unit is double-width, a larger region cannot fit this record.
        if cells > MigrationSelection::MAX_UNITS * 2 {
            return;
        }
        let Some(source) = state.pane_associations().iter().copied().find(|entry| {
            let pane = &state.geometry().panes[usize::from(entry.pane)];
            pane.content_contains(range.anchor.1 as u16, range.anchor.0 as u16)
                && pane.content_contains(range.head.1 as u16, range.head.0 as u16)
        }) else {
            return;
        };
        let rect = state.geometry().panes[usize::from(source.pane)];
        if !unoccluded_pane(state, usize::from(source.pane)) {
            return;
        }
        let capture = CapturedSelection::new(state, range);
        if capture.mappable
            && capture.pattern.len() <= MigrationSelection::MAX_UNITS
            && capture.pattern.iter().map(String::len).sum::<usize>()
                <= MigrationSelection::MAX_BYTES
        {
            self.finalized = Some(FinalizedSelection {
                source,
                rect,
                capture,
            });
        }
    }

    pub(crate) fn migration_selection(
        &self,
        pane_map: &[yinz_types::update_client::NativePaneMigration],
    ) -> Option<MigrationSelection> {
        let finalized = self.finalized.as_ref()?;
        let mut mappings = pane_map.iter().filter(|mapping| {
            mapping.source == finalized.source.terminal
                && mapping.supervisor == finalized.source.supervisor
        });
        let destination = mappings.next()?.destination;
        if mappings.next().is_some() {
            return None;
        }
        let capture = &finalized.capture;
        let saved = MigrationSelection {
            source: finalized.source,
            destination,
            pattern: capture.pattern.clone(),
            before: capture.before,
            selected: capture.selected,
            reverse: capture.reverse,
        };
        saved.valid().then_some(saved)
    }

    pub(crate) fn restore_migration_selection(
        &mut self,
        state: &TerminalState,
        saved: &MigrationSelection,
    ) {
        self.clear();
        let mut associations = state.pane_associations().iter().filter(|entry| {
            entry.terminal == saved.destination && entry.supervisor == saved.source.supervisor
        });
        let Some(association) = associations.next() else {
            return;
        };
        if associations.next().is_some() || !unoccluded_pane(state, usize::from(association.pane)) {
            return;
        }
        let pane = usize::from(association.pane);
        let index = state.geometry().panes[..pane]
            .iter()
            .filter(|pane| !pane.popup())
            .count();
        let Some(region) = Region::of(state, Some(index)) else {
            return;
        };
        if let Some((range, _)) = unique_match(
            state,
            region,
            &saved.pattern,
            saved.before,
            saved.selected,
            saved.reverse,
        ) {
            self.range = Some(range);
        }
    }

    pub(crate) fn text(&self, buffer: &ScreenBuffer) -> Option<String> {
        self.captured
            .as_ref()
            .map(|capture| capture.text.clone())
            .or_else(|| self.range.map(|range| range.text(buffer)))
    }

    pub(crate) fn resizing(
        &mut self,
        state: &crate::emulation::terminal::TerminalState,
        rows: usize,
        cols: usize,
    ) {
        if self.pending.is_none() && (rows, cols) == (state.size().rows, state.size().cols) {
            return;
        }
        if self.captured.is_none()
            && let Some(range) = self.range
            && !range.is_empty()
        {
            self.captured = Some(CapturedSelection::new(state, range));
        }
        if self.captured.is_some() {
            self.pending = Some((rows, cols));
        }
    }

    #[cfg(test)]
    pub(crate) fn apply_frame(
        &mut self,
        state: &mut crate::emulation::terminal::TerminalState,
        frame: &[u8],
    ) -> Result<crate::emulation::terminal::FrameApplied, crate::emulation::terminal::FrameError>
    {
        self.apply_frame_observed(state, frame, |_, _| {})
    }

    /// [`Self::apply_frame`], also showing `observe` the state before the frame and the frame
    /// itself once it passed validation, as the scroll animations need.
    pub(crate) fn apply_frame_observed(
        &mut self,
        state: &mut crate::emulation::terminal::TerminalState,
        frame: &[u8],
        observe: impl FnOnce(
            &crate::emulation::terminal::TerminalState,
            &yinz_types::structured_render::FrameView<'_>,
        ),
    ) -> Result<crate::emulation::terminal::FrameApplied, crate::emulation::terminal::FrameError>
    {
        let old_size = state.size();
        let mut candidate = None;
        let applied = state.apply_frame_with(frame, |old, view| {
            observe(old, view);
            let header = view.header();
            if (header.rows as usize, header.cols as usize) != (old_size.rows, old_size.cols)
                && self.captured.is_none()
                && let Some(range) = self.range.filter(|range| !range.is_empty())
            {
                // A new drag may have canceled the request-time capture while
                // the resize repaint was in flight. Read its latest old-frame
                // units here, but do not commit ownership before apply succeeds.
                candidate = Some(CapturedSelection::new(old, range));
            }
        })?;
        // Failed frames never change selection ownership. Old-grid frames can
        // arrive before the resize repaint; keep the original capture intact.
        let size = (state.size().rows, state.size().cols);
        if size != (old_size.rows, old_size.cols) && self.captured.is_none() {
            self.captured = candidate;
            if self.captured.is_none() {
                // An empty click has no text to preserve, and its old anchor
                // must not be extended by motion on the replacement grid.
                self.range = None;
            }
        }
        if let Some(capture) = &mut self.captured {
            if size != (old_size.rows, old_size.cols) || self.pending == Some(size) {
                let located = capture.locate(state);
                self.range = located.as_ref().map(|(range, _)| *range);
                capture.location = located.map(|(_, location)| location);
                if self.pending == Some(size) {
                    self.pending = None;
                }
            } else if self.range.is_some() && !capture.valid_location(state, &applied.damage) {
                self.range = None;
                capture.location = None;
            }
        }
        if self.finalized.as_ref().is_some_and(|saved| {
            // During release the source tab can disappear before Restart. Only the adopted
            // mapping can authorize a later restore of that saved selection.
            state.geometry().panes.iter().any(|pane| {
                pane.x == saved.rect.x
                    && pane.y == saved.rect.y
                    && pane.cols == saved.rect.cols
                    && pane.rows == saved.rect.rows
            }) && (!state.pane_associations().contains(&saved.source)
                || !unoccluded_pane(state, usize::from(saved.source.pane))
                || !saved.capture.valid_location(state, &applied.damage))
                || state.pane_associations().iter().any(|entry| {
                    entry.supervisor == saved.source.supervisor
                        && (entry != &saved.source
                            || state.geometry().panes[usize::from(entry.pane)] != saved.rect)
                })
        }) {
            self.finalized = None;
        }
        Ok(applied)
    }
}

impl CapturedSelection {
    fn new(state: &crate::emulation::terminal::TerminalState, range: Selection) -> Self {
        const CONTEXT: usize = 8;
        let mut capture = Self {
            text: range.text(state.screen()),
            pattern: Vec::new(),
            before: 0,
            selected: 0,
            reverse: range.anchor > range.head,
            panes: scene_panes(state).copied().collect(),
            pane_index: scene_panes(state).position(|pane| {
                pane.content_contains(range.anchor.1 as u16, range.anchor.0 as u16)
                    && pane.content_contains(range.head.1 as u16, range.head.0 as u16)
            }),
            mappable: false,
            location: None,
        };
        let Some(region) = Region::of(state, capture.pane_index) else {
            return capture;
        };
        let (start, end) = range.ordered();
        if !region.contains(start)
            || !region.contains(end)
            || (start.0 != end.0 && region.cols != state.size().cols)
        {
            return capture;
        }
        let mut before = std::collections::VecDeque::new();
        let mut after = 0;
        let mut reached_end = false;
        let mut units = Vec::new();
        for (text, unit) in region.units(state.screen()) {
            if unit.head < start {
                before.push_back((text, unit));
                if before.len() > CONTEXT {
                    before.pop_front();
                }
            } else if unit.anchor <= end {
                if capture.selected == 0 {
                    capture.before = before.len();
                    for (text, unit) in before.drain(..) {
                        capture.pattern.push(text);
                        units.push(unit);
                    }
                }
                reached_end |= unit.head >= end;
                capture.selected += 1;
                capture.pattern.push(text);
                units.push(unit);
            } else {
                capture.pattern.push(text);
                units.push(unit);
                after += 1;
                if after == CONTEXT {
                    break;
                }
            }
        }
        capture.mappable = capture.selected > 0 && reached_end;
        if capture.mappable {
            capture.location = Some(VerifiedLocation {
                units,
                panes: capture.panes.clone(),
            });
        }
        capture
    }

    fn valid_location(
        &self,
        state: &crate::emulation::terminal::TerminalState,
        damage: &crate::emulation::damage::Damage,
    ) -> bool {
        let Some(location) = &self.location else {
            return false;
        };
        if !location.panes.iter().eq(scene_panes(state)) {
            return false;
        }
        let affected = |row| match damage {
            crate::emulation::damage::Damage::Everything => true,
            crate::emulation::damage::Damage::Rows(rows) => rows.contains(&row),
        };
        location
            .units
            .iter()
            .zip(&self.pattern)
            .all(|(unit, text)| {
                if !affected(unit.anchor.0) {
                    return true;
                }
                let (row, col) = unit.anchor;
                if row >= state.size().rows || unit.head.1 >= state.size().cols {
                    return false;
                }
                let span = state.screen().unit_span(row, col);
                span.start == col
                    && span.end == unit.head.1 + 1
                    && state.screen().unit_text(row, span) == *text
            })
    }

    fn locate(
        &self,
        state: &crate::emulation::terminal::TerminalState,
    ) -> Option<(Selection, VerifiedLocation)> {
        if !self.mappable {
            return None;
        }
        let region = Region::of(state, self.pane_index)?;
        let panes: &Vec<_> = &scene_panes(state).copied().collect();
        if self.panes.len() != panes.len() {
            return None;
        }
        let signature = |pane: &yinz_types::structured_render::PaneRect| {
            (pane.flags, pane.top, pane.bottom, pane.left, pane.right)
        };
        if let Some(index) = self.pane_index {
            // No wire pane IDs: require a unique structural role as well as
            // unchanged topology, never choose among indistinguishable panes.
            let role = signature(&self.panes[index]);
            if self
                .panes
                .iter()
                .filter(|pane| signature(pane) == role)
                .count()
                != 1
                || panes.iter().filter(|pane| signature(pane) == role).count() != 1
            {
                return None;
            }
        }
        for (old, new) in self.panes.iter().zip(panes) {
            if signature(old) != signature(new) {
                return None;
            }
            for (other_old, other_new) in self.panes.iter().zip(panes) {
                if (old.x.cmp(&other_old.x), old.y.cmp(&other_old.y))
                    != (new.x.cmp(&other_new.x), new.y.cmp(&other_new.y))
                {
                    return None;
                }
            }
        }
        let (range, units) = unique_match(
            state,
            region,
            &self.pattern,
            self.before,
            self.selected,
            self.reverse,
        )?;
        Some((
            range,
            VerifiedLocation {
                units,
                panes: panes.clone(),
            },
        ))
    }
}

fn unoccluded_pane(state: &TerminalState, index: usize) -> bool {
    let Some(pane) = state.geometry().panes.get(index) else {
        return false;
    };
    let x = u32::from(pane.content_x());
    let y = u32::from(pane.content_y());
    let end_x = x + u32::from(pane.content_cols());
    let end_y = y + u32::from(pane.content_rows());
    pane.selectable()
        && !pane.popup()
        && !pane.plugin_ui()
        && state.geometry().panes[index + 1..].iter().all(|above| {
            let above_x = u32::from(above.x);
            let above_y = u32::from(above.y);
            end_x <= above_x
                || above_x + u32::from(above.cols) <= x
                || end_y <= above_y
                || above_y + u32::from(above.rows) <= y
        })
}

/// KMP bounds matching work on ambiguous or repetitive viewports.
fn unique_match(
    state: &TerminalState,
    region: Region,
    pattern: &[String],
    before: usize,
    selected: usize,
    reverse: bool,
) -> Option<(Selection, Vec<Selection>)> {
    if pattern.is_empty() || selected == 0 || before.checked_add(selected)? > pattern.len() {
        return None;
    }
    let mut prefix = vec![0; pattern.len()];
    for index in 1..pattern.len() {
        let mut matched = prefix[index - 1];
        while matched > 0 && pattern[index] != pattern[matched] {
            matched = prefix[matched - 1];
        }
        if pattern[index] == pattern[matched] {
            matched += 1;
        }
        prefix[index] = matched;
    }
    let mut positions = std::collections::VecDeque::new();
    let mut matched = 0;
    let mut found = None;
    for (text, position) in region.units(state.screen()) {
        positions.push_back(position);
        if positions.len() > pattern.len() {
            positions.pop_front();
        }
        while matched > 0 && text != pattern[matched] {
            matched = prefix[matched - 1];
        }
        if text == pattern[matched] {
            matched += 1;
        }
        if matched == pattern.len() {
            if found.is_some() {
                return None;
            }
            let start = positions[before].anchor;
            let end = positions[before + selected - 1].head;
            // A viewport-coordinate highlight cannot represent pane-local
            // wrapping without painting intervening chrome/other panes.
            if start.0 != end.0 && region.cols != state.size().cols {
                return None;
            }
            let range = if reverse {
                Selection {
                    anchor: end,
                    head: start,
                }
            } else {
                Selection {
                    anchor: start,
                    head: end,
                }
            };
            found = Some((range, positions.iter().copied().collect()));
            matched = prefix[matched - 1];
        }
    }
    found
}

#[cfg(test)]
#[path = "unit/selection_tests.rs"]
mod tests;
