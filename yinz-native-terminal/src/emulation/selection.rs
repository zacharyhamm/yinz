use crate::emulation::{damage::Damage, screen_buffer::ScreenBuffer, terminal::TerminalState};
use serde::{Deserialize, Serialize};
use std::ops::Range;
use yinz_types::structured_render::{PaneAssociation, PaneRect, PANE_FOCUSED, PANE_WANTS_MOUSE};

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

    fn aligned_to_units(mut self, buffer: &ScreenBuffer) -> Self {
        let (start, end) = if self.anchor <= self.head {
            (&mut self.anchor, &mut self.head)
        } else {
            (&mut self.head, &mut self.anchor)
        };
        start.1 = buffer.unit_span(start.0, start.1).start;
        end.1 = buffer.unit_span(end.0, end.1).end - 1;
        self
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

    #[cfg(test)]
    pub fn text(&self, buffer: &ScreenBuffer) -> String {
        self.text_outside(buffer, &[])
    }

    /// The selected text, with blanks for the cells in `hidden`.
    fn text_outside(&self, buffer: &ScreenBuffer, hidden: &[HiddenCells]) -> String {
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
                let end = span.end.max(col + 1);
                let covers = |(rows, cols): &HiddenCells| {
                    rows.contains(&row) && cols.start < end && col < cols.end
                };
                if hidden.iter().any(covers) {
                    line.extend(std::iter::repeat_n(' ', end - col));
                } else {
                    line.push_str(&buffer.unit_text(row, span));
                }
                col = end;
            }
            lines.push(line.trim_end().to_owned());
        }
        lines.join("\n")
    }
}

/// The rows and columns of cells whose text something else is drawn over, like an app in a pane.
pub(crate) type HiddenCells = (Range<usize>, Range<usize>);

/// Local selection ownership across asynchronous server resize repaints.
/// The wire format has no stable line identity or soft-wrap metadata. Copy keeps
/// its original bytes; highlights move only on a unique, unit-aligned match.
/// Until a drag ends, Copy follows the output. Afterwards it has the text that was
/// highlighted then, and the highlight goes once the cells under it show anything else.
#[derive(Default)]
pub(crate) struct LocalSelection {
    dragging: bool,
    drag_source: Option<SelectionPane>,
    range: Option<Selection>,
    captured: Option<CapturedSelection>,
    /// The text when the drag ended, or that a grid which is gone left behind.
    released: Option<String>,
    /// Copy has the text only while it is highlighted, see [`Self::tie_copy_to_highlight`].
    only_highlighted: bool,
    pending: Option<(usize, usize)>,
    finalized: Option<FinalizedSelection>,
    /// Copy leaves these out, because nobody can see what is there.
    hidden: Vec<HiddenCells>,
}

/// Selection text and neighboring display units from the release frame, bound to the
/// continuously verified pane on which the drag started.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceSelection {
    pub source: PaneAssociation,
    pattern: Vec<String>,
    before: usize,
    selected: usize,
    reverse: bool,
}

#[derive(Clone, Copy)]
struct SelectionPane {
    generation: u64,
    source: PaneAssociation,
    rect: PaneRect,
}

impl SelectionPane {
    fn at(state: &TerminalState, row: usize, col: usize) -> Option<Self> {
        let source = state.pane_associations().iter().copied().find(|entry| {
            state.geometry().panes[usize::from(entry.pane)].content_contains(col as u16, row as u16)
        })?;
        let pane = Self {
            generation: state.negotiation_generation(),
            source,
            rect: state.geometry().panes[usize::from(source.pane)],
        };
        pane.matches(state).then_some(pane)
    }

    fn matches(self, state: &TerminalState) -> bool {
        self.generation == state.negotiation_generation()
            && verified_source(state, self.source, self.rect)
    }
}

struct FinalizedSelection {
    pane: SelectionPane,
    capture: CapturedSelection,
}

impl FinalizedSelection {
    fn valid_location(
        &self,
        state: &TerminalState,
        damage: &crate::emulation::damage::Damage,
    ) -> bool {
        self.pane.matches(state) && self.capture.valid_location(state, damage, source_geometry)
    }
}

// Focus and mouse reporting change input routing without moving or obscuring a selection.
fn source_geometry(pane: &PaneRect) -> PaneRect {
    PaneRect {
        flags: pane.flags & !(PANE_FOCUSED | PANE_WANTS_MOUSE),
        ..*pane
    }
}

impl SourceSelection {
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
    /// `panes` with the flags of the last frame that kept the location, if that has changed them.
    reflagged: Option<Vec<PaneRect>>,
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

    fn units(
        self,
        buffer: &ScreenBuffer,
        bounded: bool,
    ) -> impl Iterator<Item = (String, Selection)> + '_ {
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
                if bounded {
                    buffer
                        .bounded_unit_text(row, span, SourceSelection::MAX_BYTES)
                        .unwrap_or_default()
                } else {
                    buffer.unit_text(row, span)
                },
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
        *self = Self {
            hidden: std::mem::take(&mut self.hidden),
            ..Self::default()
        };
    }

    /// Keep only `text` for Copy, from a grid that is gone. Nothing is highlighted, and no later
    /// frame can bring a highlight back.
    pub(crate) fn retain_text(&mut self, text: String) {
        *self = Self {
            released: Some(text),
            hidden: std::mem::take(&mut self.hidden),
            ..Self::default()
        };
    }

    pub(crate) fn start(&mut self, state: &TerminalState, row: usize, col: usize) {
        self.clear();
        self.dragging = true;
        self.drag_source = SelectionPane::at(state, row, col);
        self.range = Some(Selection::at(row, col));
    }

    pub(crate) fn dragging(&self) -> bool {
        self.dragging
    }

    /// End a drag whose release does not count. Its text stays for Copy.
    pub(crate) fn cancel_drag(&mut self, state: &TerminalState) {
        self.end_drag(state);
        self.drag_source = None;
    }

    /// Keep the text of the drag for Copy, if one goes on. Returns whether it did.
    fn end_drag(&mut self, state: &TerminalState) -> bool {
        let dragging = std::mem::take(&mut self.dragging);
        if dragging && self.range.is_some_and(|range| !range.is_empty()) {
            self.released = self.text(state.screen());
        }
        dragging
    }

    /// Drop the highlight once the changed rows show something else there than Copy has.
    pub(crate) fn check_highlight(&mut self, buffer: &ScreenBuffer, damage: &Damage) {
        // A selection that went through a resize checks its own place.
        let (None, Some(text), Some(range)) = (&self.captured, &self.released, self.range) else {
            return;
        };
        let affected = match damage {
            Damage::Everything => true,
            Damage::Rows(rows) => rows.iter().any(|row| range.rows().contains(row)),
        };
        if affected && range.text_outside(buffer, &self.hidden) != *text {
            self.range = None;
        }
    }

    pub(crate) fn extend(&mut self, row: usize, col: usize) {
        // Pointer motion after a resize must not revive an invalid old anchor.
        if self.dragging && self.captured.is_none() {
            self.range = self.range.map(|range| range.extended_to(row, col));
        }
    }

    pub(crate) fn finalize_selection(&mut self, state: &TerminalState) {
        if !self.end_drag(state) {
            return;
        }
        self.finalized = None;
        let Some(pane) = self.drag_source.take() else {
            return;
        };
        let Some(range) = self.range.filter(|range| !range.is_empty()) else {
            return;
        };
        if !pane.matches(state)
            || !pane
                .rect
                .content_contains(range.anchor.1 as u16, range.anchor.0 as u16)
            || !pane
                .rect
                .content_contains(range.head.1 as u16, range.head.0 as u16)
        {
            return;
        }
        // The association indexes wire geometry, while captures index the scene
        // without popups. Keep that exact pane even when rectangles overlap.
        let pane_index = state.geometry().panes[..usize::from(pane.source.pane)]
            .iter()
            .filter(|pane| !pane.popup())
            .count();
        let capture = CapturedSelection::capture(state, range, Some(pane_index), None);
        if capture.mappable
            && capture.pattern.len() <= SourceSelection::MAX_UNITS
            && capture.pattern.iter().map(String::len).sum::<usize>() <= SourceSelection::MAX_BYTES
        {
            self.finalized = Some(FinalizedSelection { pane, capture });
        }
    }

    /// Restore a recorded selection on the first frame of a reopened window. Migration
    /// remaps terminal ids, so the pane is identified by its supervisor alone, which must
    /// name exactly one live association. The recorded units must still match exactly one
    /// range in that pane.
    pub(crate) fn restore(
        &mut self,
        state: &TerminalState,
        saved: &SourceSelection,
    ) -> Result<(), &'static str> {
        if !saved.valid() {
            return Err("the recorded selection is invalid");
        }
        let mut matching = state
            .pane_associations()
            .iter()
            .filter(|entry| entry.supervisor == saved.source.supervisor);
        let source = *matching.next().ok_or("its pane is no longer shown")?;
        if matching.next().is_some() {
            return Err("its pane is ambiguous");
        }
        let rect = *state
            .geometry()
            .panes
            .get(usize::from(source.pane))
            .ok_or("its pane has no geometry")?;
        let pane = SelectionPane {
            generation: state.negotiation_generation(),
            source,
            rect,
        };
        if !pane.matches(state) {
            return Err("its pane cannot be verified");
        }
        let pane_index = state.geometry().panes[..usize::from(source.pane)]
            .iter()
            .filter(|pane| !pane.popup())
            .count();
        let region = Region::of(state, Some(pane_index)).ok_or("its pane is not selectable")?;
        let (range, _) = unique_match(
            state,
            region,
            &saved.pattern,
            saved.before,
            saved.selected,
            saved.reverse,
        )
        .ok_or("its text no longer matches exactly once")?;
        self.clear();
        self.dragging = true;
        self.drag_source = Some(pane);
        self.range = Some(range);
        self.finalize_selection(state);
        Ok(())
    }

    pub(crate) fn source_selection(&self, state: &TerminalState) -> Option<SourceSelection> {
        let finalized = self.finalized.as_ref()?;
        let capture = &finalized.capture;
        if !finalized.valid_location(state, &crate::emulation::damage::Damage::Everything) {
            return None;
        }
        let region = Region::of(state, capture.pane_index)?;
        let (range, _) = unique_match(
            state,
            region,
            &capture.pattern,
            capture.before,
            capture.selected,
            capture.reverse,
        )?;
        if range != self.range?.aligned_to_units(state.screen()) {
            return None;
        }
        let saved = SourceSelection {
            source: finalized.pane.source,
            pattern: capture.pattern.clone(),
            before: capture.before,
            selected: capture.selected,
            reverse: capture.reverse,
        };
        saved.valid().then_some(saved)
    }

    /// The session got a press, which may select text there. From now on Copy has this selection
    /// only while it is highlighted, so that it never copies text that nothing on screen shows.
    /// The text itself stays, because a resize can bring the highlight back.
    pub(crate) fn tie_copy_to_highlight(&mut self) {
        self.only_highlighted = true;
    }

    /// The text that Copy has once the grid of this selection is gone, and the highlight with it.
    pub(crate) fn text_without_highlight(&self, buffer: &ScreenBuffer) -> Option<String> {
        // A press that never moved selected nothing, which Copy must not write.
        if self.only_highlighted || self.range.is_some_and(|range| range.is_empty()) {
            return None;
        }
        self.text(buffer)
    }

    pub(crate) fn text(&self, buffer: &ScreenBuffer) -> Option<String> {
        if self.only_highlighted && self.range.is_none_or(|range| range.is_empty()) {
            return None;
        }
        self.captured
            .as_ref()
            .map(|capture| capture.text.clone())
            .or_else(|| self.released.clone())
            .or_else(|| {
                self.range
                    .map(|range| range.text_outside(buffer, &self.hidden))
            })
    }

    /// What the current frame hides. Text that was kept for Copy before stays, without a
    /// highlight if this hides or uncovers some of it.
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn hide(&mut self, buffer: &ScreenBuffer, hidden: Vec<HiddenCells>) {
        if self.hidden != hidden {
            self.hidden = hidden;
            self.check_highlight(buffer, &Damage::Everything);
        }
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
            self.captured = Some(CapturedSelection::new(state, range, &self.hidden));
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
        let mut source_scrolled = false;
        let applied = state.apply_frame_with(frame, |old, view| {
            observe(old, view);
            if view.has_scroll_record()
                && let Some(saved) = &self.finalized
            {
                // The release coordinates belong to the old viewport. Even a unique
                // match at those coordinates can be on a different scrollback line.
                source_scrolled = view.scroll().lines_for(saved.pane.source.pane).is_some();
            }
            let header = view.header();
            if (header.rows as usize, header.cols as usize) != (old_size.rows, old_size.cols)
                && self.captured.is_none()
                && let Some(range) = self.range.filter(|range| !range.is_empty())
            {
                // A new drag may have canceled the request-time capture while
                // the resize repaint was in flight. Read its latest old-frame
                // units here, but do not commit ownership before apply succeeds.
                candidate = Some(CapturedSelection::new(old, range, &self.hidden));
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
            } else if self.range.is_some() {
                if capture.valid_location(state, &applied.damage, source_geometry) {
                    // The next resize tells the panes apart by their flags, which can be these
                    // or the original ones again.
                    let reflagged: Vec<_> = capture
                        .panes
                        .iter()
                        .zip(scene_panes(state))
                        .map(|(pane, now)| PaneRect {
                            flags: now.flags,
                            ..*pane
                        })
                        .collect();
                    capture.reflagged = (reflagged != capture.panes).then_some(reflagged);
                } else {
                    self.range = None;
                    capture.location = None;
                }
            }
        }
        self.check_highlight(state.screen(), &applied.damage);
        // Losing the pane even for one accepted frame breaks the drag's provenance.
        // Keep the local highlight and ordinary copy behavior through release.
        if applied.cleared || self.drag_source.is_some_and(|pane| !pane.matches(state)) {
            self.drag_source = None;
        }
        if applied.cleared
            || source_scrolled
            || self
                .finalized
                .as_ref()
                .is_some_and(|saved| !saved.valid_location(state, &applied.damage))
        {
            self.finalized = None;
        }
        Ok(applied)
    }
}

impl CapturedSelection {
    fn new(
        state: &crate::emulation::terminal::TerminalState,
        range: Selection,
        hidden: &[HiddenCells],
    ) -> Self {
        let pane_index = scene_panes(state).position(|pane| {
            pane.content_contains(range.anchor.1 as u16, range.anchor.0 as u16)
                && pane.content_contains(range.head.1 as u16, range.head.0 as u16)
        });
        let text = range.text_outside(state.screen(), hidden);
        Self::capture(state, range, pane_index, Some(text))
    }

    fn capture(
        state: &TerminalState,
        range: Selection,
        pane_index: Option<usize>,
        text: Option<String>,
    ) -> Self {
        const CONTEXT: usize = 8;
        let bounded = text.is_none();
        let mut capture = Self {
            text: text.unwrap_or_default(),
            pattern: Vec::new(),
            before: 0,
            selected: 0,
            reverse: range.anchor > range.head,
            panes: scene_panes(state).copied().collect(),
            reflagged: None,
            pane_index,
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
        let mut bytes = 0;
        for (text, unit) in region.units(state.screen(), bounded) {
            if unit.head < start {
                bytes += text.len();
                before.push_back((text, unit));
                if before.len() > CONTEXT
                    && let Some((removed, _)) = before.pop_front()
                {
                    bytes -= removed.len();
                }
            } else if bounded
                && (text.is_empty()
                    || bytes.saturating_add(text.len()) > SourceSelection::MAX_BYTES
                    || capture.pattern.len() >= SourceSelection::MAX_UNITS)
            {
                return capture;
            } else if unit.anchor <= end {
                bytes += text.len();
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
                bytes += text.len();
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
        geometry: impl Fn(&PaneRect) -> PaneRect,
    ) -> bool {
        let Some(location) = &self.location else {
            return false;
        };
        if !location
            .panes
            .iter()
            .map(&geometry)
            .eq(scene_panes(state).map(&geometry))
        {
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
                    && state
                        .screen()
                        .bounded_unit_text(row, span, text.len())
                        .as_ref()
                        == Some(text)
            })
    }

    fn locate(
        &self,
        state: &crate::emulation::terminal::TerminalState,
    ) -> Option<(Selection, VerifiedLocation)> {
        self.locate_among(&self.panes, state).or_else(|| {
            let reflagged = self.reflagged.as_ref()?;
            self.locate_among(reflagged, state)
        })
    }

    /// Find the selection again if `captured` are the same panes as the ones in `state`.
    fn locate_among(
        &self,
        captured: &[PaneRect],
        state: &crate::emulation::terminal::TerminalState,
    ) -> Option<(Selection, VerifiedLocation)> {
        if !self.mappable {
            return None;
        }
        let region = Region::of(state, self.pane_index)?;
        let panes: &Vec<_> = &scene_panes(state).copied().collect();
        if captured.len() != panes.len() {
            return None;
        }
        let signature = |pane: &yinz_types::structured_render::PaneRect| {
            (pane.flags, pane.top, pane.bottom, pane.left, pane.right)
        };
        if let Some(index) = self.pane_index {
            // No wire pane IDs: require a unique structural role as well as
            // unchanged topology, never choose among indistinguishable panes.
            let role = signature(&captured[index]);
            if captured
                .iter()
                .filter(|pane| signature(pane) == role)
                .count()
                != 1
                || panes.iter().filter(|pane| signature(pane) == role).count() != 1
            {
                return None;
            }
        }
        for (old, new) in captured.iter().zip(panes) {
            if signature(old) != signature(new) {
                return None;
            }
            for (other_old, other_new) in captured.iter().zip(panes) {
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

fn verified_source(state: &TerminalState, source: PaneAssociation, rect: PaneRect) -> bool {
    let pane = usize::from(source.pane);
    let mut matching = state
        .pane_associations()
        .iter()
        .filter(|entry| entry.terminal == source.terminal || entry.supervisor == source.supervisor);
    matching.next() == Some(&source)
        && matching.next().is_none()
        && state
            .geometry()
            .panes
            .get(pane)
            .is_some_and(|current| source_geometry(current) == source_geometry(&rect))
        && unoccluded_pane(state, pane)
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
    let bounded = pattern
        .iter()
        .all(|text| text.len() <= SourceSelection::MAX_BYTES);
    for (text, position) in region.units(state.screen(), bounded) {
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
