//! Panes drawn from cells of their own text size: their glyphs and scenes, which surface a pointer is
//! over, local selection in them, and the text size shortcut.
use super::*;
use crate::emulation::pane_surface::PaneSurface;
use crate::render::bar_rows::{BarPlace, BarRows};
use crate::render::cursor_trail::{TrailGrid, TrailPane};
use crate::render::renderer::{PaneLayer, PanePass};
use crate::render::scene::{cut_out, CellRect, HeldOut, Rect};
use crate::text::font::{CellAdjust, CellMetrics};
use yinz_types::pointer::PointerOffset;
use yinz_types::structured_render::{PaneMetrics, PaneMouse, ScaledCells, TextScale};

/// The grid containing the cursor, positioned relative to the frame.
pub(super) struct CursorGrid<'a> {
    pub state: &'a TerminalState,
    pub cache: &'a GlyphCache,
    pub selection: Option<&'a LocalSelection>,
    pub grid: TrailGrid,
    pub pane_area: Option<HeldOut>,
}

#[derive(Default)]
pub(super) struct ScaledPanes {
    /// Glyphs at each text size on screen, made when a pane first needs them.
    glyphs: Vec<ScaledGlyphs>,
    /// The cells at every text size, and what they were measured for. A size whose glyphs turned
    /// out unusable has the normal cell here, so the server gives it no grid.
    measured: std::cell::RefCell<Option<(MeasuredFor, ScaledCells)>>,
    /// See [`App::compact_row`].
    compact_row: std::cell::OnceCell<Option<(u32, u32)>>,
    /// One scene per surface, keyed by the surface's id.
    scenes: Vec<(u64, RetainedScene)>,
    /// The surface a local selection was made in, and that selection. The window has one local
    /// selection: while this is set, [`App::selection`] is empty. When the surface ends, the
    /// selected text moves there.
    selection: Option<(u64, LocalSelection)>,
}

impl ScaledPanes {
    /// Repaint a row of the surface with this id. One without a scene is drawn whole anyway.
    pub(super) fn mark_row(&mut self, id: u64, row: usize) {
        if let Some((_, scene)) = self.scenes.iter_mut().find(|(at, _)| *at == id) {
            scene.mark_row(row);
        }
    }
}

struct ScaledGlyphs {
    scale: TextScale,
    options: FontOptions,
    cache: GlyphCache,
}

/// What the cells depend on besides the fonts, whose change forgets them.
#[derive(PartialEq)]
struct MeasuredFor {
    font_size: Option<f32>,
    zoom: f32,
    scale: f64,
    adjust: CellAdjust,
}

/// What a pointer is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PointerTarget {
    /// A cell of the frame's grid.
    Base(usize, usize),
    /// A cell of the pane surface with this id.
    Pane(u64, usize, usize),
    /// Pixels of a pane beyond its last whole cell, where nothing starts.
    Padding,
}

/// The cell an input method shows its candidates beside.
pub(super) struct CursorArea {
    /// Its pixels from the grid's origin.
    pub place: (i32, i32),
    pub cell: (u32, u32),
    /// The frame's row it starts in. A notch band moves its rows on its own.
    pub row: usize,
}

fn wire_size(metrics: CellMetrics) -> (u16, u16) {
    (
        metrics.width.min(4096) as u16,
        metrics.height.min(4096) as u16,
    )
}

/// The text size a key press asks for: Ctrl+Alt+Shift, or Command+Option, with minus, plus or
/// zero. The unmodified key decides, because Option composes other characters on macOS.
fn text_size_chord(press: &keyboard::Press) -> Option<PaneTextSize> {
    let modifiers = press.modifiers;
    let control = modifiers.control_key() && modifiers.shift_key() && !modifiers.super_key();
    let command = modifiers.super_key() && !modifiers.control_key();
    if !modifiers.alt_key() || !(control || command) {
        return None;
    }
    let Key::Character(key) = press.unmodified.as_ref().unwrap_or(&press.logical) else {
        return None;
    };
    match key.as_str() {
        "-" | "_" => Some(PaneTextSize::Smaller),
        "+" | "=" => Some(PaneTextSize::Larger),
        "0" | ")" => Some(PaneTextSize::Reset),
        _ => None,
    }
}

impl App {
    /// The cell measurements this window has now, without an epoch or revision.
    pub(super) fn measured_metrics(&self) -> PaneMetrics {
        PaneMetrics {
            normal: wire_size(self.cache.metrics()),
            scaled: self.scaled_cells(),
            ..Default::default()
        }
    }

    /// Whether the server knows every text size and not compact alone.
    fn steps_text_sizes(&self) -> bool {
        self.state
            .negotiated(yinz_types::render_negotiation::PANE_TEXT_SCALES)
    }

    fn scaled_cells(&self) -> ScaledCells {
        let inputs = MeasuredFor {
            font_size: self.settings.font_size,
            zoom: self.zoom,
            scale: self.scale,
            adjust: self.active_fonts.cell,
        };
        let mut measured = self.scaled.measured.borrow_mut();
        let cells = match &*measured {
            Some((made_for, cells)) if *made_for == inputs => *cells,
            _ => {
                let cells = ScaledCells::measure(|text| {
                    wire_size(self.cache.scaled_metrics(
                        pane_raster_size(&self.settings, text, self.zoom, self.scale),
                        &self.active_fonts,
                    ))
                });
                *measured = Some((inputs, cells));
                cells
            },
        };
        if self.steps_text_sizes() {
            cells
        } else {
            ScaledCells::compact(cells.get(TextScale::COMPACT))
        }
    }

    /// Drop a pane's own cells once this window measures the normal cell or the one of its text
    /// size differently than its grid, and everything kept for surfaces that are gone, except the
    /// selected text. The frame shows the pane's outer cells until the server sends a grid for the
    /// new measurements. A finished selection whose cells changed loses its highlight.
    pub(super) fn sync_pane_surfaces(&mut self) {
        let now = self.measured_metrics();
        let mut ended = self.state.take_ended_pane_surfaces();
        if let Some(shown) = self.state.pane_grids.as_ref().map(|grids| grids.metrics) {
            ended.extend(self.state.drop_pane_surfaces(|scale| {
                shown.normal != now.normal || shown.cell(scale) != now.cell(scale)
            }));
        }
        let state = &self.state;
        self.scaled
            .scenes
            .retain(|(id, _)| state.surfaces().any(|surface| surface.id() == *id));
        self.scaled
            .glyphs
            .retain(|glyphs| state.surfaces().any(|s| s.scale() == glyphs.scale));
        self.retain_ended_selection(&ended);
        if let Some((selection, surface)) = self.scaled_selection() {
            selection.check_highlight(surface.state().screen(), surface.damage());
        }
    }

    /// Once the surface of the local selection is gone, keep the text it covered for Copy, as
    /// a normal pane's selection does, and drop its highlight. `ended` are the surfaces that
    /// just went away.
    fn retain_ended_selection(&mut self, ended: &[PaneSurface]) {
        let Some((id, selection)) = self
            .scaled
            .selection
            .take_if(|(id, _)| !self.state.pane_surfaces().iter().any(|s| s.id() == *id))
        else {
            return;
        };
        if let Some(surface) = ended.iter().find(|surface| surface.id() == id)
            && let Some(text) = selection.text_without_highlight(surface.state().screen())
        {
            self.selection.retain_text(text);
        }
    }

    /// Glyphs made with the previous fonts no longer apply, whatever their options say.
    pub(super) fn forget_pane_glyphs(&mut self) {
        self.scaled.glyphs.clear();
        self.scaled.measured.take();
        self.scaled.compact_row.take();
        self.scaled.scenes.clear();
    }

    /// When glyphs that did not fit the atlas of a pane's text size may be tried again.
    pub(super) fn pane_glyphs_retry_at(&self) -> Option<Instant> {
        self.scaled
            .glyphs
            .iter()
            .filter_map(|glyphs| glyphs.cache.retry_at())
            .min()
    }

    #[cfg(test)]
    pub(super) fn pane_scene(&self, id: u64) -> Option<&RetainedScene> {
        let mut scenes = self.scaled.scenes.iter();
        scenes.find_map(|(at, scene)| (*at == id).then_some(scene))
    }

    /// How many text sizes have glyphs.
    #[cfg(test)]
    pub(super) fn pane_glyph_sizes(&self) -> usize {
        self.scaled.glyphs.len()
    }

    fn pane_glyphs(&self, scale: TextScale) -> Option<&ScaledGlyphs> {
        self.scaled
            .glyphs
            .iter()
            .find(|glyphs| glyphs.scale == scale)
    }

    fn surface(&self, id: u64) -> Option<&PaneSurface> {
        self.state.surfaces().find(|surface| surface.id() == id)
    }

    /// The part of the frame a surface replaces, and what covers it. The index is that of its
    /// pane in the geometry.
    fn surface_area(&self, surface: &PaneSurface) -> Option<(usize, HeldOut)> {
        if let Some(title) = surface.title() {
            let index = usize::from(title.pane);
            let held = HeldOut::title(self.state.geometry(), title)?;
            return Some((index, held));
        }
        let index = self
            .state
            .pane_grids
            .as_ref()?
            .panes
            .iter()
            .position(|grid| grid.token == surface.token())?;
        let held = HeldOut::below_header(self.state.geometry(), index, surface.header())?;
        Some((index, held))
    }

    /// The surface whose pane has the visible cursor. The frame's cursor, its trail and the
    /// input method follow this one instead.
    pub(super) fn cursor_surface(&self) -> Option<&PaneSurface> {
        self.state
            .pane_surfaces()
            .iter()
            .find(|surface| surface.state().cursor_is_visible())
    }

    /// Whether any drawn text or cursor blinks.
    pub(super) fn anything_blinks(&self, cursor: CursorOptions) -> bool {
        blink_active(&self.state, cursor)
            || self
                .state
                .pane_surfaces()
                .iter()
                .any(|surface| blink_active(surface.state(), cursor))
    }

    pub(super) fn mark_blinking_panes(&mut self, cursor: CursorOptions) {
        for surface in self.state.pane_surfaces() {
            if let Some((_, scene)) = self
                .scaled
                .scenes
                .iter_mut()
                .find(|(id, _)| *id == surface.id())
            {
                scene.mark(&blink_damage(surface.state(), cursor));
            }
        }
    }

    /// Repaint the row of a cursor in a pane surface after its options changed.
    pub(super) fn mark_pane_cursor(&mut self) -> bool {
        let Some((id, row)) = self
            .cursor_surface()
            .map(|surface| (surface.id(), surface.state().cursor_position().0))
        else {
            return false;
        };
        self.scaled.mark_row(id, row);
        true
    }

    pub(super) fn mark_pane_scenes(&mut self) {
        for (_, scene) in &mut self.scaled.scenes {
            scene.mark_everything();
        }
    }

    /// Take what the surfaces replace out of the frame and rebuild their changed rows. Returns
    /// each surface's id and area, in paint order.
    pub(super) fn refresh_pane_surfaces(
        &mut self,
        preedit: Option<&Preedit>,
        window: (u32, u32),
        origin: (i32, i32),
        band: Option<Band>,
        now: Instant,
    ) -> Vec<(u64, HeldOut)> {
        self.sync_pane_surfaces();
        self.prepare_pane_glyphs();
        let areas: Vec<(u64, usize, HeldOut)> = self
            .state
            .surfaces()
            .filter_map(|surface| {
                let (index, held) = self.surface_area(surface)?;
                Some((surface.id(), index, held))
            })
            .collect();
        // An animation would hold a pane's header rows out of the frame too. A title is outside
        // of what an animation moves.
        let animated: Vec<usize> = areas
            .iter()
            .filter(|(id, ..)| self.surface(*id).is_some_and(|s| s.title().is_none()))
            .map(|(_, index, _)| *index)
            .collect();
        self.scroll_animations.cancel_panes(&animated);
        let mut held = self.scroll_animations.held_out(&self.state);
        held.extend(areas.iter().map(|(_, _, held)| held.clone()));
        self.retained.set_held_out(held);
        if areas.is_empty() {
            return Vec::new();
        }

        let cursor_surface = self.cursor_surface().map(PaneSurface::id);
        let cursor = self.cursor_options();
        let transparency = self.effective_transparency();
        let edges = self.button_edges();
        let contrast = self.settings.minimum_contrast_ratio();
        let frame = self.frame_grid(window, origin, band);
        let mut places: Vec<_> = areas
            .iter()
            .filter_map(|(id, _, held)| {
                let surface = self.surface(*id)?;
                let cell = self.pane_glyphs(surface.scale())?.cache.metrics();
                let size = surface.state().size();
                let places = match self.bar_rows(surface, held, frame) {
                    Some(bar) => bar.places(size.cols, cell),
                    None => margin_buttons(
                        surface.state(),
                        0,
                        cell,
                        frame.pane_margins(held.content.pixels(frame.normal), size, cell),
                    ),
                };
                Some((*id, places))
            })
            .collect();
        for surface in self.state.surfaces_mut() {
            let id = surface.id();
            let damage = surface.take_damage();
            let at = match self.scaled.scenes.iter().position(|(at, _)| *at == id) {
                Some(at) => at,
                None => {
                    self.scaled.scenes.push((id, RetainedScene::new()));
                    self.scaled.scenes.len() - 1
                },
            };
            let scene = &mut self.scaled.scenes[at].1;
            scene.mark(&damage);
            scene.set_transparency(transparency);
            scene.set_contrast(contrast);
            let places = places.iter_mut().find(|(at, _)| *at == id);
            let places = places.map(|(_, places)| std::mem::take(places));
            scene.set_buttons(edges, places.unwrap_or_default());
            scene.set_title(surface.title().map(|_| {
                let lines = surface.lines().iter();
                lines.map(|(column, _)| *column).collect()
            }));
            scene.set_selection(
                self.scaled
                    .selection
                    .as_ref()
                    .filter(|(selected, _)| *selected == id)
                    .and_then(|(_, selection)| selection.range()),
            );
        }
        let state = &self.state;
        for glyphs in &mut self.scaled.glyphs {
            let scenes = self.scaled.scenes.iter_mut();
            let mut scenes: Vec<_> = scenes
                .filter_map(|(id, scene)| {
                    let surface = state
                        .surfaces()
                        .find(|surface| surface.id() == *id && surface.scale() == glyphs.scale)?;
                    Some((
                        scene,
                        SceneInputs {
                            state: surface.state(),
                            phase: self.blink,
                            paints: &self.paints,
                            cursor,
                            hovered_link: None,
                            preedit: preedit.filter(|_| cursor_surface == Some(*id)),
                        },
                    ))
                })
                .collect();
            RetainedScene::refresh_shared(&mut scenes, &mut glyphs.cache, now);
        }
        areas.into_iter().map(|(id, _, held)| (id, held)).collect()
    }

    /// Make glyphs in the window's current fonts for every text size on screen.
    /// [`Self::sync_pane_surfaces`] drops those of other sizes. A size without usable glyphs counts
    /// as normal text until the fonts are measured again: its panes show the frame's cells, and
    /// [`App::sync_pane_metrics`] tells the server, so input agrees with them.
    pub(super) fn prepare_pane_glyphs(&mut self) {
        let mut shown: Vec<_> = self.state.surfaces().map(PaneSurface::scale).collect();
        shown.sort_unstable();
        shown.dedup();
        // The server sized the grids for these cells.
        let expected = self.measured_metrics();
        shown.retain(|scale| {
            self.make_pane_glyphs(*scale);
            let made = self
                .pane_glyphs(*scale)
                .map(|glyphs| wire_size(glyphs.cache.metrics()));
            if let Some(made) = made
                && made != expected.cell(*scale)
            {
                log::error!(
                    "glyphs for a pane at {}% have cells of {made:?}, not {:?}",
                    scale.percent(),
                    expected.cell(*scale)
                );
            }
            made != Some(expected.cell(*scale))
        });
        if shown.is_empty() {
            return;
        }
        if let Some((_, cells)) = self.scaled.measured.get_mut() {
            *cells = ScaledCells::measure(|scale| {
                if shown.contains(&scale) {
                    expected.normal
                } else {
                    cells.get(scale)
                }
            });
        }
        self.sync_pane_surfaces();
    }

    /// Measure a text size as `cell`, which its glyphs do not have.
    #[cfg(test)]
    pub(super) fn mismeasure_pane_text(&mut self, text: TextScale, cell: (u16, u16)) {
        self.measured_metrics();
        let (_, cells) = self.scaled.measured.get_mut().as_mut().unwrap();
        *cells = ScaledCells::measure(|scale| {
            if scale == text {
                cell
            } else {
                cells.get(scale)
            }
        });
    }

    pub(super) fn pane_font_options(&self, scale: TextScale) -> FontOptions {
        let label =
            |font: &Option<LabelFont>| font.as_ref().map(|font| font.scaled(scale.factor()));
        FontOptions {
            buttons: label(&self.active_fonts.buttons),
            titles: label(&self.active_fonts.titles),
            size: pane_raster_size(&self.settings, scale, self.zoom, self.scale).clamp(
                crate::text::font::MIN_FONT_SIZE,
                crate::text::font::MAX_FONT_SIZE,
            ),
            ..self.active_fonts.clone()
        }
    }

    /// The heights of a compact cell and of its letters. A notch band needs them before the first
    /// pane arrives, and also while no pane is compact.
    pub(super) fn compact_row(&self) -> Option<(u32, u32)> {
        *self.scaled.compact_row.get_or_init(|| {
            let options = self.pane_font_options(TextScale::COMPACT);
            match crate::text::font::FontStack::build(&options) {
                Ok(fonts) => Some((fonts.metrics().height, fonts.text_span().height)),
                Err(error) => {
                    log::error!("compact pane fonts are unavailable: {error:#}");
                    None
                },
            }
        })
    }

    fn make_pane_glyphs(&mut self, scale: TextScale) {
        let options = self.pane_font_options(scale);
        if self
            .pane_glyphs(scale)
            .is_some_and(|glyphs| glyphs.options == options)
        {
            return;
        }
        self.scaled.glyphs.retain(|glyphs| glyphs.scale != scale);
        match crate::text::font::FontStack::build(&options) {
            Ok(fonts) => self.scaled.glyphs.push(ScaledGlyphs {
                scale,
                options,
                cache: GlyphCache::new(fonts),
            }),
            Err(error) => log::error!(
                "fonts for a pane at {}% are unavailable: {error:#}",
                scale.percent()
            ),
        }
    }

    /// The draw pass for refreshed surfaces. The window's own surfaces are away for the draw, so
    /// what is measured from them comes in: the window's size, and the notch `band`.
    pub(super) fn pane_pass(
        &self,
        areas: &[(u64, HeldOut)],
        window: (u32, u32),
        origin: (i32, i32),
        band: Option<Band>,
    ) -> Option<PanePass<'_>> {
        let frame = self.frame_grid(window, origin, band);
        let normal = frame.normal;
        let layers: Vec<_> = areas
            .iter()
            .filter_map(|(id, held)| {
                let surface = self.surface(*id)?;
                let (_, scene) = self.scaled.scenes.iter().find(|(at, _)| at == id)?;
                let atlas = self
                    .scaled
                    .glyphs
                    .iter()
                    .position(|glyphs| glyphs.scale == surface.scale())?;
                let cell = self.scaled.glyphs[atlas].cache.metrics();
                let area = held.content.pixels(normal);
                let size = surface.state().size();
                if let Some(bar) = self.bar_rows(surface, held, frame) {
                    let mut fill = bar.fill(
                        surface.state(),
                        &self.paints,
                        cell,
                        self.effective_transparency(),
                        window.0,
                    );
                    if let Some(edges) = self.button_edges() {
                        fill.extend(crate::render::scene::placed_edges(
                            surface.state(),
                            &self.paints,
                            cell,
                            edges,
                            &bar.places(size.cols, cell),
                        ));
                    }
                    let lines = bar.parts.first().map(|part| {
                        let row = held.content.y as u32;
                        let top = match band.filter(|band| row < band.rows) {
                            Some(band) => band.cell_y(row),
                            None => origin.1 + (row * normal.height) as i32,
                        };
                        crate::render::scene::title_lines(
                            surface.lines(),
                            &self.paints,
                            scene.contrast(),
                            normal,
                            cell,
                            top,
                            part.span.clone(),
                        )
                    });
                    return Some(PaneLayer {
                        atlas,
                        rows: scene.rows(),
                        fill,
                        lines: lines.unwrap_or_default(),
                        origin: (area.left, area.top),
                        regions: vec![],
                        bar: Some(bar),
                    });
                }
                let left_over = frame.pane_margins(area, size, cell);
                let mut fill = crate::render::scene::padding_rects(
                    surface.state(),
                    &self.paints,
                    cell,
                    self.effective_transparency(),
                    left_over,
                );
                if let Some(edges) = self.button_edges() {
                    fill.extend(crate::render::scene::placed_edges(
                        surface.state(),
                        &self.paints,
                        cell,
                        edges,
                        &margin_buttons(surface.state(), 0, cell, left_over),
                    ));
                }
                let mut regions = held.regions(normal);
                for region in &mut regions {
                    frame.extend_pane(region);
                }
                Some(PaneLayer {
                    atlas,
                    rows: scene.rows(),
                    fill,
                    origin: (area.left, area.top),
                    lines: vec![],
                    regions,
                    bar: None,
                })
            })
            .collect();
        (!layers.is_empty()).then(|| PanePass {
            atlases: self
                .scaled
                .glyphs
                .iter()
                .map(|glyphs| glyphs.cache.atlases())
                .collect(),
            layers,
        })
    }

    /// Leave the window background visible through transparent edges, even
    /// when the base grid has a different colour under this surface.
    pub(super) fn cut_out_panes(
        &self,
        pass: &PanePass<'_>,
        margins: &mut Vec<Rect>,
        origin: (i32, i32),
    ) {
        let size = self.state.size();
        let cell = self.cache.metrics();
        let right = (size.cols as u32 * cell.width) as i32;
        let bottom = (size.rows as u32 * cell.height) as i32;
        for layer in &pass.layers {
            if let Some(bar) = &layer.bar {
                bar.cut_out_of(margins, origin);
            } else {
                for region in &layer.regions {
                    if region.left < 0
                        || region.top < 0
                        || region.right > right
                        || region.bottom > bottom
                    {
                        cut_out(margins, region);
                    }
                }
            }
        }
    }

    /// Where this window draws the rows of a bar or a pane title.
    fn bar_rows(
        &self,
        surface: &PaneSurface,
        held: &HeldOut,
        mut frame: FrameGrid,
    ) -> Option<BarRows> {
        if !surface.bar() {
            return None;
        }
        let cache = &self.pane_glyphs(surface.scale())?.cache;
        if surface.title().is_some() {
            frame.bottom_extra = 0;
        }
        Some(
            BarPlace {
                held,
                rows: surface.state().size().rows,
                own: cache.metrics(),
                text: cache.text_span(),
                frame,
            }
            .rows(),
        )
    }

    /// The pointer over the tab bar as if the bar's rows filled its pane from the top
    /// without gaps, which is how the session finds the bar's cell. `pointer` is relative to a
    /// grid drawn whole at `origin`. Below that grid it takes the last row, as in [`App::cell`].
    /// `None` over anything else.
    pub(super) fn bar_pointer(
        &self,
        pointer: (f64, f64),
        origin: (i32, i32),
        window: (u32, u32),
    ) -> Option<(f64, f64)> {
        let normal = self.cache.metrics();
        let size = self.state.size();
        if pointer.1 < f64::from(origin.1) {
            return None;
        }
        let bars = self.state.pane_surfaces().iter();
        bars.filter(|surface| surface.bar()).find_map(|surface| {
            let (_, held) = self.surface_area(surface)?;
            let (row, col) = pointer_cell(pointer, origin, normal, size);
            if !held.holds(row, col) {
                return None;
            }
            let band = self.padding_layout().band_origin(origin, normal);
            let bar = self.bar_rows(surface, &held, self.frame_grid(window, origin, band))?;
            let top = f64::from(origin.1) + f64::from(held.content.pixels(normal).top);
            let pixel = bar.pixel(self.pointer.1, row)?;
            let own = self.pane_glyphs(surface.scale())?.cache.metrics();
            let grid = surface.state().size();
            let x = bar.pointer_x(self.pointer, grid.cols, own);
            let cell = pointer_cell((x, pixel), (bar.left, 0), own, grid);
            let y = top + pixel + self.to_line(Some(surface.id()), cell, own);
            // Never redirect the click into a popup over another cell of the bar.
            let (row, col) = pointer_cell((x, y), origin, normal, size);
            held.holds(row, col).then_some((x, y))
        })
    }

    /// How far below a pointer in this cell the row is whose text it is on, in the cells of a surface
    /// or of the frame. The window moves the lines beside the tabs between their rows, and each can
    /// have a target of its own. A button takes the pointer in all its rows, so nothing changes there.
    pub(super) fn to_line(
        &self,
        surface: Option<u64>,
        (row, col): (usize, usize),
        metrics: CellMetrics,
    ) -> f64 {
        let state = match surface {
            Some(id) => self.surface(id).map(PaneSurface::state),
            None => Some(&self.state),
        };
        if state.is_none_or(|state| state.screen().cell(row, col).button().is_some()) {
            return 0.0;
        }
        let line = self.text_row(surface, row, col);
        (line as f64 - row as f64) * f64::from(metrics.height)
    }

    fn frame_cursor_pane(&self) -> Option<TrailPane> {
        let grids = self.state.pane_grids.as_ref()?;
        let (row, col) = self.state.cursor_position();
        let (pane, grid) = self
            .state
            .geometry()
            .panes
            .iter()
            .zip(&grids.panes)
            .rfind(|(pane, _)| CellRect::outer_of(pane).contains(row, col))?;
        // A hidden frame cursor over a scaled pane does not mean it returned to normal.
        if !self.state.cursor_is_visible() && grid.has_grid() {
            return None;
        }
        // The topmost pane may be a popup, which has no stable token.
        (grid.token != 0).then(|| TrailPane {
            token: grid.token,
            content: CellRect::content_of(pane),
        })
    }

    pub(super) fn cursor_grid(&self) -> Option<CursorGrid<'_>> {
        let Some(surface) = self.cursor_surface() else {
            return Some(CursorGrid {
                state: &self.state,
                cache: &self.cache,
                selection: Some(&self.selection),
                pane_area: None,
                grid: TrailGrid {
                    pane: self.frame_cursor_pane(),
                    surface: None,
                    origin: (0, 0),
                    size: self.state.size(),
                    metrics: self.cache.metrics(),
                },
            });
        };
        let (_, held) = self.surface_area(surface)?;
        let area = held.content.pixels(self.cache.metrics());
        let cache = &self.pane_glyphs(surface.scale())?.cache;
        Some(CursorGrid {
            state: surface.state(),
            cache,
            selection: self
                .scaled
                .selection
                .as_ref()
                .filter(|(id, _)| *id == surface.id())
                .map(|(_, selection)| selection),
            grid: TrailGrid {
                pane: Some(TrailPane {
                    token: surface.token(),
                    content: held.content,
                }),
                surface: Some(surface.id()),
                origin: (area.left, area.top),
                size: surface.state().size(),
                metrics: cache.metrics(),
            },
            pane_area: Some(held),
        })
    }

    /// The input method area of a cursor in a pane surface.
    pub(super) fn pane_cursor_area(&self) -> Option<CursorArea> {
        let cursor = self.cursor_grid()?;
        cursor.grid.surface?;
        let normal = self.cache.metrics();
        let cell = cursor.grid.metrics;
        let (row, col) = cursor.state.cursor_position();
        let place = (
            cursor.grid.origin.0 + (col as u32 * cell.width) as i32,
            cursor.grid.origin.1 + (row as u32 * cell.height) as i32,
        );
        Some(CursorArea {
            place,
            cell: (cell.width, cell.height),
            row: place.1.max(0) as usize / normal.height.max(1) as usize,
        })
    }

    /// A pointer event measured against the grids of the frame on screen.
    fn measured_pointer(&self, event: MouseEvent) -> Option<PaneMouse> {
        let window = self.surfaces.as_ref().map_or((0, 0), Surfaces::size);
        let origin = self.content_origin(window);
        self.measured_pointer_at(event, origin, self.grid_pointer(window, origin))
    }

    pub(super) fn measured_pointer_at(
        &self,
        event: MouseEvent,
        origin: (i32, i32),
        pointer: (f64, f64),
    ) -> Option<PaneMouse> {
        let grids = self.state.pane_grids.as_ref()?;
        let (row, col) = (event.position.line() as usize, event.position.column());
        let (dx, dy) = self.pixels_in_cell(pointer, origin, (row, col));
        Some(PaneMouse {
            epoch: grids.metrics.epoch,
            revision: grids.metrics.revision,
            token: grids.target(self.state.geometry(), col as u16, row as u16),
            dx,
            dy,
            event,
        })
    }

    /// The pointer's pixels from the top-left corner of a cell of the frame, up to its last ones.
    fn pixels_in_cell(
        &self,
        pointer: (f64, f64),
        origin: (i32, i32),
        (row, col): (usize, usize),
    ) -> (u16, u16) {
        let cell = self.cache.metrics();
        let offset = |v: f64, o: i32, i: usize, w: u32| {
            ((v - f64::from(o)) as usize)
                .saturating_sub(i * w as usize)
                .min((w as usize).saturating_sub(1)) as u16
        };
        (
            offset(pointer.0, origin.0, col, cell.width),
            offset(pointer.1, origin.1, row, cell.height),
        )
    }

    pub(super) fn pointer_offset(
        &self,
        pointer: (f64, f64),
        origin: (i32, i32),
        cell: (usize, usize),
    ) -> Option<PointerOffset> {
        let metrics = self.cache.metrics();
        PointerOffset::new(
            self.pixels_in_cell(pointer, origin, cell),
            (
                u16::try_from(metrics.width).ok()?,
                u16::try_from(metrics.height).ok()?,
            ),
        )
    }

    /// The surface and cell under the pointer. Popups, frames and header rows belong to the frame.
    pub(super) fn pointer_target(&self) -> PointerTarget {
        let (row, col) = self.cell();
        // The frame's cells under a title are not what the window shows there.
        let on_title = self.state.title_surfaces().iter().any(|surface| {
            self.surface_area(surface)
                .is_some_and(|(_, held)| held.holds(row, col))
        });
        if on_title {
            return PointerTarget::Padding;
        }
        let base = PointerTarget::Base(row, col);
        let event = MouseEvent::new_buttonless_motion(Position::new(row as i32, col as u16));
        let (Some(grids), Some(pointer)) =
            (self.state.pane_grids.as_ref(), self.measured_pointer(event))
        else {
            return base;
        };
        let Some(surface) = self
            .state
            .pane_surfaces()
            .iter()
            .find(|surface| surface.token() == pointer.token)
        else {
            return base;
        };
        match grids.local(self.state.geometry(), pointer) {
            Some(Some((col, row))) => PointerTarget::Pane(surface.id(), row.into(), col.into()),
            Some(None) => base,
            None => PointerTarget::Padding,
        }
    }

    /// The surface and cell whose text is under the pointer. Links, selection and copy all use
    /// this, so they agree with what is drawn there. Beside a notch that can be in another row than
    /// [`Self::pointer_target`], because the window moves titles to the middle of their buttons.
    pub(super) fn text_target(&self) -> PointerTarget {
        match self.pointer_target() {
            PointerTarget::Base(row, col) => {
                PointerTarget::Base(self.text_row(None, row, col), col)
            },
            PointerTarget::Pane(id, row, col) => {
                PointerTarget::Pane(id, self.text_row(Some(id), row, col), col)
            },
            PointerTarget::Padding => PointerTarget::Padding,
        }
    }

    /// The row whose text the pointer is on in a surface, or in the frame, if the pointer is in
    /// this cell.
    fn text_row(&self, surface: Option<u64>, row: usize, col: usize) -> usize {
        let y = self.pointer.1.floor() as i32;
        let Some(id) = surface else {
            let window = self.surfaces.as_ref().map_or((0, 0), Surfaces::size);
            let y = y - self.content_origin(window).1;
            let text = self.cache.text_span();
            return self.retained.text_row(&self.state, text, (row, col), y);
        };
        let scene = self.scaled.scenes.iter().find(|(at, _)| *at == id);
        let surface = self.surface(id);
        let glyphs = surface.and_then(|surface| self.pane_glyphs(surface.scale()));
        match (scene, surface, glyphs) {
            (Some((_, scene)), Some(surface), Some(glyphs)) => {
                scene.text_row(surface.state(), glyphs.cache.text_span(), (row, col), y)
            },
            _ => row,
        }
    }

    pub(super) fn link_under_pointer(&self) -> Option<links::LinkRun> {
        match self.text_target() {
            PointerTarget::Base(row, col) => links::run_at(self.state.screen(), row, col),
            PointerTarget::Pane(id, row, col) => {
                links::run_at(self.surface(id)?.state().screen(), row, col)
            },
            PointerTarget::Padding => None,
        }
    }

    /// Start a local selection in the surface under the pointer, clearing any other.
    pub(super) fn start_selection(&mut self) {
        self.paste_worker.selection += 1;
        let target = self.text_target();
        self.clear_selection();
        match target {
            PointerTarget::Base(row, col) => self.selection.start(&self.state, row, col),
            PointerTarget::Pane(id, row, col) => {
                let mut selection = LocalSelection::default();
                if let Some(surface) = self.surface(id) {
                    selection.start(surface.state(), row, col);
                    self.scaled.selection = Some((id, selection));
                }
            },
            PointerTarget::Padding => {},
        }
        self.pacer.schedule();
    }

    /// Whether a local selection is highlighted or starts. Copy can have text without one.
    pub(super) fn has_local_selection(&self) -> bool {
        self.selection.range().is_some()
            || self
                .scaled
                .selection
                .as_ref()
                .is_some_and(|(_, selection)| selection.range().is_some())
    }

    /// The local selection in a pane's own cells, and the surface it was made in.
    fn scaled_selection(&mut self) -> Option<(&mut LocalSelection, &PaneSurface)> {
        let (id, selection) = self.scaled.selection.as_mut()?;
        let surfaces = self.state.pane_surfaces();
        let surface = surfaces.iter().find(|surface| surface.id() == *id)?;
        Some((selection, surface))
    }

    pub(super) fn selection_dragging(&self) -> bool {
        self.selection.dragging()
            || self
                .scaled
                .selection
                .as_ref()
                .is_some_and(|(_, selection)| selection.dragging())
    }

    /// Extend the local selection to the pointer. It stays in the surface it started in, ending
    /// at that surface's edge.
    pub(super) fn extend_selection(&mut self) {
        let (row, col) = self.cell();
        if let Some(id) = self.scaled.selection.as_ref().map(|(id, _)| *id) {
            let event = MouseEvent::new_buttonless_motion(Position::new(row as i32, col as u16));
            let cell = self.surface(id).and_then(|surface| {
                let grids = self.state.pane_grids.as_ref()?;
                let pointer = self.measured_pointer(event)?;
                let (col, row) = grids.project(self.state.geometry(), pointer, surface.token())?;
                let size = surface.state().size();
                let row = row.clamp(0, size.rows as i32 - 1) as usize;
                let col = col.clamp(0, size.cols as i32 - 1) as usize;
                Some((self.text_row(Some(id), row, col), col))
            });
            if let Some(((_, selection), (row, col))) = self.scaled.selection.as_mut().zip(cell) {
                selection.extend(row, col);
            }
        } else {
            let row = self.text_row(None, row, col);
            self.selection.extend(row, col);
        }
        self.pacer.schedule();
    }

    pub(super) fn finish_selection(&mut self) {
        self.selection.finalize_selection(&self.state);
        if let Some((selection, surface)) = self.scaled_selection() {
            selection.finalize_selection(surface.state());
        }
        self.pacer.schedule();
    }

    pub(super) fn cancel_selection_drag(&mut self) {
        self.selection.cancel_drag(&self.state);
        // One whose surface just went away ends with it, in `retain_ended_selection`.
        if let Some((selection, surface)) = self.scaled_selection() {
            selection.cancel_drag(surface.state());
        }
    }

    /// The session gets a left press, see [`LocalSelection::tie_copy_to_highlight`].
    pub(super) fn tie_copy_to_highlight(&mut self) {
        self.selection.tie_copy_to_highlight();
        if let Some((_, selection)) = &mut self.scaled.selection {
            selection.tie_copy_to_highlight();
        }
    }

    pub(super) fn clear_selection(&mut self) {
        self.selection.clear();
        self.scaled.selection = None;
    }

    /// Forget a selection in the surface of one of these panes, by their index in the geometry.
    #[cfg(target_os = "linux")]
    pub(super) fn drop_pane_selection(&mut self, panes: &[usize]) {
        let Some(id) = self.scaled.selection.as_ref().map(|(id, _)| *id) else {
            return;
        };
        let pane = self
            .surface(id)
            .and_then(|surface| self.surface_area(surface));
        if pane.is_some_and(|(pane, _)| panes.contains(&pane)) {
            self.scaled.selection = None;
            self.pacer.schedule();
        }
    }

    pub(super) fn selected_text(&self) -> Option<String> {
        match &self.scaled.selection {
            Some((id, selection)) => selection.text(self.surface(*id)?.state().screen()),
            None => self.selection.text(self.state.screen()),
        }
    }

    /// Let the same keys zoom the window if the pane has no choice of sizes.
    pub(super) fn text_size_key(&mut self, press: &keyboard::Press) -> Result<bool> {
        let Some(choice) = text_size_chord(press) else {
            return Ok(false);
        };
        self.change_pane_text_size(choice)
    }

    /// Whether this key is for the text of the pane that has the focus.
    pub(super) fn sizes_pane_text(&self, press: &keyboard::Press) -> bool {
        text_size_chord(press).is_some() && self.pane_text_is_changeable()
    }

    fn pane_text_is_changeable(&self) -> bool {
        self.state.pane_grids.as_ref().is_some_and(|grids| {
            // Popups are painted last, so a focused one is found first.
            self.state
                .geometry()
                .panes
                .iter()
                .rposition(|pane| pane.focused())
                .and_then(|index| grids.panes.get(index))
                .is_some_and(|grid| grid.changeable)
        })
    }

    /// The server applies each key press or wheel step to the pane focused when it arrives.
    pub(super) fn change_pane_text_size(&mut self, choice: PaneTextSize) -> Result<bool> {
        let changeable = self.pane_text_is_changeable();
        if changeable {
            let choice = match choice {
                PaneTextSize::Smaller if !self.steps_text_sizes() => PaneTextSize::Compact,
                PaneTextSize::Larger if !self.steps_text_sizes() => PaneTextSize::Normal,
                choice => choice,
            };
            self.tabs = Default::default();
            if self.preview_visible {
                // Clearing the tabs also cancels the click deadline. A resize may get no reply.
                self.pacer.schedule();
            }
            let message = ClientToServerMsg::PaneTextSize(choice);
            if self.input_waits() {
                // A click before it can move the focus.
                self.hold_input(paste::Held::Input(message));
            } else {
                self.send(message)?;
            }
        }
        Ok(changeable)
    }
}
