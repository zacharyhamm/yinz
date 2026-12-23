use crate::emulation::color::{Contrast, Srgb};
use crate::emulation::damage::Damage;
use crate::emulation::screen_buffer::TermSize;
use crate::emulation::selection::Selection;
use crate::emulation::terminal::{GraphicsStamp, TerminalState};
use crate::input::links::LinkRun;
use crate::render::atlas::GlyphCache;
use crate::render::scene::SceneInputs;
use crate::render::scene::{
    self, ButtonEdges, CursorOptions, HeldOut, ImageKey, ImageQuad, PixelRect, Rect, RowContext,
    RowPlace, RowScene, RowScratch, Transparency, UnderlineSpan,
};
use crate::text::font::{CellMetrics, TextSpan};
use std::time::Instant;

fn next_identity() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static IDENTITIES: AtomicU64 = AtomicU64::new(1);
    IDENTITIES.fetch_add(1, Ordering::Relaxed)
}

pub struct RetainedScene {
    identity: u64,
    width: u32,
    height: u32,
    clear: Srgb,
    transparency: Transparency,
    contrast: Contrast,
    rows: Vec<RowScene>,
    underline_spans: Vec<Vec<UnderlineSpan>>,
    underline_metrics: Option<(u32, u32)>,
    rect_scratch: Vec<Rect>,
    dirty: Vec<bool>,
    everything: bool,
    images: Vec<ImageQuad>,
    held_images: Option<Vec<ImageQuad>>,
    resident_images: Vec<ImageKey>,
    placed: Option<(GraphicsStamp, u32, u32)>,
    replaced_images: bool,
    held: Vec<HeldOut>,
    held_changed: bool,
    selection: Option<Selection>,
    button_edges: Option<ButtonEdges>,
    places: Vec<RowPlace>,
    title: Option<Vec<usize>>,
    generation: u64,
    scratch: RowScratch,
    rebuilt_everything: bool,
    rebuilt_rows: Vec<usize>,
    rebuilt_solid_rows: Vec<usize>,
}

impl Default for RetainedScene {
    fn default() -> Self {
        Self::new()
    }
}

impl RetainedScene {
    pub fn new() -> Self {
        Self {
            identity: next_identity(),
            width: 0,
            height: 0,
            clear: [0, 0, 0],
            transparency: Transparency::OPAQUE,
            contrast: Contrast::new(1.0),
            rows: Vec::new(),
            underline_spans: Vec::new(),
            underline_metrics: None,
            rect_scratch: Vec::new(),
            dirty: Vec::new(),
            everything: true,
            images: Vec::new(),
            held_images: None,
            resident_images: Vec::new(),
            placed: None,
            replaced_images: true,
            held: Vec::new(),
            held_changed: false,
            selection: None,
            button_edges: None,
            places: Vec::new(),
            title: None,
            generation: 0,
            scratch: RowScratch::default(),
            rebuilt_everything: true,
            rebuilt_rows: Vec::new(),
            rebuilt_solid_rows: Vec::new(),
        }
    }

    pub fn identity(&self) -> u64 {
        self.identity
    }

    pub fn clear(&self) -> Srgb {
        self.clear
    }

    pub fn transparency(&self) -> Transparency {
        self.transparency
    }

    pub fn set_transparency(&mut self, transparency: Transparency) {
        if self.transparency != transparency {
            self.transparency = transparency;
            self.everything = true;
        }
    }

    pub fn set_contrast(&mut self, minimum: f32) {
        if self.contrast.minimum() != minimum {
            self.contrast = Contrast::new(minimum);
            self.everything = true;
        }
    }

    pub fn forget_contrast(&mut self) {
        self.contrast = Contrast::new(self.contrast.minimum());
    }

    pub fn rows(&self) -> &[RowScene] {
        &self.rows
    }

    pub fn images(&self) -> &[ImageQuad] {
        self.held_images.as_deref().unwrap_or(&self.images)
    }

    pub fn all_images(&self) -> &[ImageQuad] {
        &self.images
    }

    pub fn contrast(&self) -> &Contrast {
        &self.contrast
    }

    pub fn set_held_out(&mut self, held: Vec<HeldOut>) {
        if held == self.held {
            return;
        }
        let spans: Vec<(usize, usize)> = self
            .held
            .iter()
            .chain(held.iter())
            .map(|held| (held.content.y, held.content.rows))
            .collect();
        for (top, rows) in spans {
            for row in top..top + rows {
                self.mark_row(row);
            }
        }
        self.held = held;
        self.held_changed = true;
    }

    pub fn set_selection(&mut self, selection: Option<Selection>) {
        if selection == self.selection {
            return;
        }
        let rows: Vec<usize> = self
            .selection
            .iter()
            .chain(selection.iter())
            .flat_map(Selection::rows)
            .collect();
        for row in rows {
            self.mark_row(row);
        }
        self.selection = selection;
    }

    /// Sets the columns with border lines if the whole scene is a pane's title.
    pub fn set_title(&mut self, title: Option<Vec<usize>>) {
        if self.title != title {
            self.title = title;
            self.everything = true;
        }
    }

    /// Sets the edges of buttons, if they have any, and where the rows are that the window places
    /// itself.
    pub fn set_buttons(&mut self, edges: Option<ButtonEdges>, mut places: Vec<RowPlace>) {
        if edges != self.button_edges {
            self.button_edges = edges;
            self.everything = true;
        }
        if edges.is_none() {
            // Labels end where a cut row does. Only edges depend on the other places, which change
            // with every pixel of the window.
            places.retain(|place| place.slot.is_some() || place.right < 0);
        }
        if places == self.places {
            return;
        }
        let (before, after) = (&self.places, &places);
        let changed: Vec<_> = before
            .iter()
            .filter(|place| !after.contains(place))
            .chain(after.iter().filter(|place| !before.contains(place)))
            .collect();
        // Where a title goes depends on all the rows it is centred in, also on one that is gone.
        let titles = changed.iter().any(|place| place.slot.is_some());
        let centred = after.iter().filter(|place| titles && place.slot.is_some());
        let rows: Vec<usize> = changed
            .iter()
            .copied()
            .chain(centred)
            .map(|place| place.row)
            .collect();
        for row in rows {
            self.mark_row(row);
        }
        self.places = places;
    }

    /// The row whose text shows at `y` in the column of a cell, which the window can move beside a
    /// notch. `y` is measured as in the places of [`Self::set_buttons`].
    pub(crate) fn text_row(
        &self,
        state: &TerminalState,
        text: TextSpan,
        cell: (usize, usize),
        y: i32,
    ) -> usize {
        scene::text_row(state, &self.places, text, cell, y)
    }

    pub fn resident_images(&self) -> &[ImageKey] {
        &self.resident_images
    }

    pub fn replaced_images(&self) -> bool {
        self.replaced_images
    }

    pub fn rebuilt_everything(&self) -> bool {
        self.rebuilt_everything
    }

    pub fn rebuilt_rows(&self) -> &[usize] {
        &self.rebuilt_rows
    }

    pub(crate) fn rebuilt_solid_rows(&self) -> &[usize] {
        &self.rebuilt_solid_rows
    }

    pub fn mark_everything(&mut self) {
        self.everything = true;
    }

    pub fn mark_row(&mut self, row: usize) {
        if self.everything {
            return;
        }
        match self.dirty.get_mut(row) {
            Some(flag) => *flag = true,
            None => self.everything = true,
        }
    }

    pub fn mark(&mut self, damage: &Damage) {
        match damage {
            Damage::Everything => self.mark_everything(),
            Damage::Rows(rows) => rows.iter().for_each(|row| self.mark_row(*row)),
        }
    }

    pub fn refresh(&mut self, inputs: SceneInputs<'_>, cache: &mut GlyphCache) {
        self.refresh_at(inputs, cache, Instant::now());
    }

    /// [`Self::refresh`] with an explicit clock for the atlas overflow retry, which
    /// [`GlyphCache::retry_at`] turns into a loop wake.
    pub(crate) fn refresh_at(
        &mut self,
        inputs: SceneInputs<'_>,
        cache: &mut GlyphCache,
        now: Instant,
    ) {
        // Before any row is shaped, so a full rebuild of this grid, the atlas
        // retry below and a freshly replaced cache all keep their runs.
        cache.fit_shaped_runs(inputs.state.size());
        self.refresh_once(inputs, cache);
        if cache.exhausted() && cache.may_flush(now) {
            // The retry sees the already updated placement/held state. Keep
            // damage from either pass, scoped to this public refresh only.
            let replaced_images = self.replaced_images;
            cache.flush();
            self.refresh_once(inputs, cache);
            self.replaced_images |= replaced_images;
            if cache.exhausted() {
                cache.note_overflow(now);
            }
        }
        cache.settled();
    }

    /// Refresh scenes that share one glyph cache. An overflow flushes the cache once for all of
    /// them, so no scene keeps glyph positions from before another scene's flush.
    pub(crate) fn refresh_shared(
        scenes: &mut [(&mut RetainedScene, SceneInputs<'_>)],
        cache: &mut GlyphCache,
        now: Instant,
    ) {
        let cells = scenes.iter().map(|(_, inputs)| {
            let size = inputs.state.size();
            size.rows * size.cols
        });
        cache.fit_shaped_runs(TermSize {
            rows: 1,
            cols: cells.sum(),
        });
        for (scene, inputs) in scenes.iter_mut() {
            scene.refresh_once(*inputs, cache);
        }
        if cache.exhausted() && cache.may_flush(now) {
            cache.flush();
            for (scene, inputs) in scenes.iter_mut() {
                scene.refresh_once(*inputs, cache);
            }
            if cache.exhausted() {
                cache.note_overflow(now);
            }
        }
        cache.settled();
    }

    fn refresh_once(&mut self, inputs: SceneInputs<'_>, cache: &mut GlyphCache) {
        let state = inputs.state;
        let mut context = RowContext::new(inputs, cache)
            .with_transparency(self.transparency)
            .with_contrast(&self.contrast)
            .with_held_out(&self.held)
            .with_selection(self.selection.as_ref())
            .with_buttons(self.button_edges, &self.places)
            .with_title(self.title.as_deref());
        let (width, height) = (context.width(), context.height());
        if self.generation != cache.generation()
            || self.rows.len() != context.size.rows
            || (self.width, self.height) != (width, height)
            || self.clear != context.clear
        {
            self.everything = true;
        }
        self.generation = cache.generation();
        self.width = width;
        self.height = height;
        self.clear = context.clear;
        self.rows.resize_with(context.size.rows, RowScene::default);
        self.underline_spans
            .resize_with(context.size.rows, Vec::new);
        self.dirty.resize(context.size.rows, true);
        let stroke = cache.underline_stroke();
        let underline_metrics = (context.metrics.underline_top, stroke);
        let underline_changed =
            self.underline_metrics.replace(underline_metrics) != Some(underline_metrics);

        // Images use the cell grid, independent of text baseline/decorations.
        let placed = (
            state.graphics_stamp(),
            context.metrics.width,
            context.metrics.height,
        );
        self.replaced_images = self.placed != Some(placed);
        if self.replaced_images {
            self.images = scene::images_of(state, context.metrics);
            self.resident_images = scene::resident_images(state);
            self.placed = Some(placed);
        }
        if self.replaced_images || self.held_changed {
            self.held_images = held_images(&self.images, &self.held, context.metrics);
            self.replaced_images = true;
            self.held_changed = false;
        }

        if self.button_edges.is_some() && !self.everything {
            // Whether a button has a bottom edge depends on the row below it.
            for row in 1..self.rows.len() {
                if self.dirty[row] && !self.dirty[row - 1] && scene::has_buttons(state, row - 1) {
                    self.dirty[row - 1] = true;
                }
            }
        }
        // Where a title goes depends on every row of its button. This comes after every other
        // reason to rebuild a row, or a title would be rebuilt where the session has it.
        let centred = || {
            let centred = self.places.iter().filter(|place| place.slot.is_some());
            centred.map(|place| place.row)
        };
        if self.everything || centred().any(|row| self.dirty.get(row) == Some(&true)) {
            for row in centred() {
                if let Some(dirty) = self.dirty.get_mut(row) {
                    *dirty = true;
                }
            }
            context.center_buttons(cache.text_span());
        }

        self.rebuilt_rows.clear();
        self.rebuilt_solid_rows.clear();
        self.rebuilt_everything = self.everything;
        for row in 0..self.rows.len() {
            if !(self.everything || self.dirty[row]) {
                if underline_changed
                    && scene::refresh_underlines(
                        &mut self.rows[row].rects,
                        &mut self.underline_spans[row],
                        context.metrics,
                        stroke,
                        &mut self.rect_scratch,
                    )
                {
                    self.rebuilt_solid_rows.push(row);
                }
                continue;
            }
            scene::build_row_with_underlines(
                &context,
                cache,
                row,
                &mut self.scratch,
                &mut self.rows[row],
                Some(&mut self.underline_spans[row]),
            );
            self.dirty[row] = false;
            if !self.everything {
                self.rebuilt_rows.push(row);
                self.rebuilt_solid_rows.push(row);
            }
        }
        self.everything = false;
    }
}

fn held_images(
    images: &[ImageQuad],
    held: &[HeldOut],
    metrics: CellMetrics,
) -> Option<Vec<ImageQuad>> {
    if held.is_empty() {
        return None;
    }
    let regions: Vec<PixelRect> = held.iter().flat_map(|held| held.regions(metrics)).collect();
    Some(
        images
            .iter()
            .filter(|image| {
                let area = scene::image_area(image);
                !regions
                    .iter()
                    .any(|region| region.intersection(&area).is_some())
            })
            .cloned()
            .collect(),
    )
}

/// Whether the drawn cursor blinks: it is visible and its effective options blink.
fn cursor_blinks(state: &TerminalState, cursor: CursorOptions) -> bool {
    state.cursor_is_visible() && cursor.blinks(state.cursor_is_blinking())
}

/// Whether the scene depends on the blink phase: some cell blinks or the drawn cursor
/// blinks. While false, the blink timer stays idle and the phase may be reset freely.
pub fn blink_active(state: &TerminalState, cursor: CursorOptions) -> bool {
    state.has_blinking_cells() || cursor_blinks(state, cursor)
}

/// The rows a blink phase flip changes: blinking rows plus the drawn blinking cursor's
/// row. Empty exactly when [`blink_active`] is false.
pub fn blink_damage(state: &TerminalState, cursor: CursorOptions) -> Damage {
    let mut rows: Vec<usize> = state.screen().blinking_rows().collect();
    if cursor_blinks(state, cursor) {
        rows.push(state.cursor_position().0);
    }
    Damage::Rows(rows)
}

pub fn composing_rows(state: &TerminalState, drawn: Option<usize>) -> Vec<usize> {
    let cursor = state.cursor_position().0;
    match drawn {
        Some(row) if row != cursor => vec![cursor, row],
        _ => vec![cursor],
    }
}

pub fn hover_rows(run: Option<&LinkRun>) -> Vec<usize> {
    run.map(|run| run.spans.iter().map(|(row, _, _)| *row).collect())
        .unwrap_or_default()
}

#[cfg(test)]
pub(crate) mod test_helpers;

#[cfg(test)]
mod tests;
