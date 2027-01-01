use std::collections::HashMap;
use std::ops::Range;

use anyhow::{anyhow, Result};
use glow::HasContext;

use crate::render::atlas::Atlases;
use crate::render::bar_rows::BarRows;
use crate::render::graphics::ShaderDialect;
use crate::render::retained::RetainedScene;
use crate::render::scene::{ImageKey, ImageQuad, PixelRect};

mod atlas_upload;
mod background;
mod images;
mod pictures;
pub(crate) mod programs;
mod rows;
mod swipe;
mod vertices;

use atlas_upload::{atlas_texture, upload_atlas, AtlasTexture};
use images::{ImageBatch, ImageDepth, ImageTexture};
pub use pictures::PanePicture;
use programs::{
    attribute, draw_pass, link, premultiplied_blending, solid_pass, textured_pass, trail_pass,
    COLOR_FRAGMENT, COPY_FRAGMENT, GLYPH_FRAGMENT, GLYPH_VERTEX, SOLID_FRAGMENT, SOLID_VERTEX,
    TRAIL_FRAGMENT, TRAIL_VERTEX,
};
pub use swipe::SwipeSide;

use rows::{draw_rows, sync_rows, RowChanges, RowVertices};
use vertices::{
    bytemuck_cast, push_glyph_vertices, push_image_vertices, push_solid_vertices,
    push_trail_vertices, quad_corners,
};

const SOLID_STRIDE: i32 = 5 * 4;
const TRAIL_STRIDE: i32 = 6 * 4;
const GLYPH_STRIDE: i32 = 7 * 4;
const VERTICES_PER_QUAD: usize = 6;
const SLOT_QUADS: usize = 4;
const WHOLE_BUFFER_DIVISOR: usize = 2;

/// Notch mode's top band: the first `rows` rows are drawn from `origin` inside the band's
/// `height`, and every other row is drawn with the frame's own origin below it. The band's rows
/// are `pitch` apart. That can be less than a `cell`, of which they then show only the part
/// that starts `crop` below its top.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Band {
    pub origin: (i32, i32),
    pub height: u32,
    pub rows: u32,
    pub cell: u32,
    pub pitch: u32,
    pub crop: u32,
}

impl Band {
    /// Where a notice starts: at the band's bottom edge, so the notch hides none of it.
    pub fn notice_origin(self) -> (i32, i32) {
        (self.origin.0, self.height as i32)
    }

    /// The y of the top of a row's cell, which can be above the part of it that shows.
    pub fn cell_y(self, row: u32) -> i32 {
        self.origin.1 + (row * self.pitch) as i32 - self.crop as i32
    }

    /// Where a grid of whole cells starts if its `row` is where the band has it.
    pub fn grid_y(self, row: u32) -> i32 {
        self.cell_y(row) - (row * self.cell) as i32
    }
}

#[derive(Clone, Copy, Default)]
pub struct Frame<'a> {
    pub origin: (i32, i32),
    /// Whether the image of [`Renderer::set_background`] shows through the scene.
    pub background: bool,
    pub band: Option<Band>,
    pub margins: &'a [crate::render::scene::Rect],
    pub panes: Option<&'a PanePass<'a>>,
    /// Drawn over all cells, and under everything that the window puts over its session.
    pub pictures: &'a [PanePicture<'a>],
    pub layer: Option<&'a crate::render::scroll_animation::ScrollLayer>,
    pub trail: Option<&'a crate::render::cursor_trail::TrailMesh>,
    pub splash: Option<&'a crate::render::scene::RowScene>,
    pub focus: Option<&'a crate::render::scene::RowScene>,
    pub notice: Option<&'a crate::render::scene::RowScene>,
}

#[derive(Clone, Copy, PartialEq)]
enum PanePaint {
    Background,
    Glyphs,
    Both,
}

/// Panes drawn from their own cells over the base grid, with their own glyph cache.
pub struct PanePass<'a> {
    /// The glyphs of each text size the layers use.
    pub atlases: Vec<Atlases<'a>>,
    pub layers: Vec<PaneLayer<'a>>,
}

pub struct PaneLayer<'a> {
    /// Which of the pass's atlases has this pane's glyphs.
    pub atlas: usize,
    pub rows: &'a [crate::render::scene::RowScene],
    /// Colours that continue past the pane's whole cells.
    pub fill: Vec<crate::render::scene::Rect>,
    /// Where the pane's first cell is, from the base grid's origin.
    pub origin: (i32, i32),
    /// The visible parts of the pane, from the base grid's origin.
    pub regions: Vec<PixelRect>,
    /// The border lines of a pane title, over its rows. They are placed as `fill` is.
    pub lines: Vec<crate::render::scene::Rect>,
    /// Where the rows of a bar or a pane title are drawn. They then ignore `origin` and `regions`, and
    /// `fill` starts at the window's top and the bar's first cell.
    pub(crate) bar: Option<BarRows>,
}

struct Pass {
    program: glow::Program,
    vertex_array: glow::VertexArray,
    buffer: glow::Buffer,
    viewport: Option<glow::UniformLocation>,
    origin: Option<glow::UniformLocation>,
}

pub struct Renderer {
    gl: glow::Context,
    solid: Pass,
    glyph: Pass,
    color: Pass,
    image: Pass,
    fade: Pass,
    layer_solid: Pass,
    layer_glyph: Pass,
    layer_color: Pass,
    layer_image: Pass,
    trail: Pass,
    copy: Pass,
    background: Option<background::Background>,
    swipe: Option<swipe::SwipeTargets>,
    tabs: HashMap<String, swipe::Target>,
    layer_vertices: Vec<f32>,
    mask_atlas: AtlasTexture,
    color_atlas: AtlasTexture,
    /// The mask and color textures of each of [`PanePass::atlases`].
    pane_atlases: Vec<(AtlasTexture, AtlasTexture)>,
    /// By [`PanePicture::source`].
    pictures: HashMap<u64, pictures::PictureTexture>,
    images: HashMap<ImageKey, ImageTexture>,
    image_vertices: Vec<f32>,
    image_batches: Vec<ImageBatch>,
    #[cfg(test)]
    image_syncs: usize,
    #[cfg(test)]
    image_uploads: usize,
    solid_rows: RowVertices,
    glyph_rows: RowVertices,
    color_rows: RowVertices,
    row_scratch: Vec<f32>,
    retained: Option<u64>,
}

impl Renderer {
    pub fn new(gl: glow::Context) -> Result<Self> {
        let version = gl.version();
        let dialect =
            ShaderDialect::for_context(version.is_embedded, version.major, version.minor)?;
        unsafe {
            let solid_program = link(&gl, dialect, SOLID_VERTEX, SOLID_FRAGMENT)?;
            let trail_program = link(&gl, dialect, TRAIL_VERTEX, TRAIL_FRAGMENT)?;
            let glyph_program = link(&gl, dialect, GLYPH_VERTEX, GLYPH_FRAGMENT)?;
            let color_program = link(&gl, dialect, GLYPH_VERTEX, COLOR_FRAGMENT)?;
            let copy_program = link(&gl, dialect, GLYPH_VERTEX, COPY_FRAGMENT)?;

            let solid = Pass {
                viewport: gl.get_uniform_location(solid_program, "u_viewport"),
                origin: gl.get_uniform_location(solid_program, "u_origin"),
                program: solid_program,
                vertex_array: gl.create_vertex_array().map_err(|e| anyhow!(e))?,
                buffer: gl.create_buffer().map_err(|e| anyhow!(e))?,
            };
            gl.bind_vertex_array(Some(solid.vertex_array));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(solid.buffer));
            attribute(&gl, solid_program, "a_position", 2, SOLID_STRIDE, 0);
            attribute(&gl, solid_program, "a_color", 3, SOLID_STRIDE, 2 * 4);

            let glyph = Pass {
                viewport: gl.get_uniform_location(glyph_program, "u_viewport"),
                origin: gl.get_uniform_location(glyph_program, "u_origin"),
                program: glyph_program,
                vertex_array: gl.create_vertex_array().map_err(|e| anyhow!(e))?,
                buffer: gl.create_buffer().map_err(|e| anyhow!(e))?,
            };
            gl.bind_vertex_array(Some(glyph.vertex_array));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(glyph.buffer));
            attribute(&gl, glyph_program, "a_position", 2, GLYPH_STRIDE, 0);
            attribute(&gl, glyph_program, "a_texcoord", 2, GLYPH_STRIDE, 2 * 4);
            attribute(&gl, glyph_program, "a_color", 3, GLYPH_STRIDE, 4 * 4);

            let color = Pass {
                viewport: gl.get_uniform_location(color_program, "u_viewport"),
                origin: gl.get_uniform_location(color_program, "u_origin"),
                program: color_program,
                vertex_array: gl.create_vertex_array().map_err(|e| anyhow!(e))?,
                buffer: gl.create_buffer().map_err(|e| anyhow!(e))?,
            };
            gl.bind_vertex_array(Some(color.vertex_array));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(color.buffer));
            attribute(&gl, color_program, "a_position", 2, GLYPH_STRIDE, 0);
            attribute(&gl, color_program, "a_texcoord", 2, GLYPH_STRIDE, 2 * 4);
            attribute(&gl, color_program, "a_color", 3, GLYPH_STRIDE, 4 * 4);

            let image = Pass {
                viewport: gl.get_uniform_location(color_program, "u_viewport"),
                origin: gl.get_uniform_location(color_program, "u_origin"),
                program: color_program,
                vertex_array: gl.create_vertex_array().map_err(|e| anyhow!(e))?,
                buffer: gl.create_buffer().map_err(|e| anyhow!(e))?,
            };
            gl.bind_vertex_array(Some(image.vertex_array));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(image.buffer));
            attribute(&gl, color_program, "a_position", 2, GLYPH_STRIDE, 0);
            attribute(&gl, color_program, "a_texcoord", 2, GLYPH_STRIDE, 2 * 4);
            attribute(&gl, color_program, "a_color", 3, GLYPH_STRIDE, 4 * 4);

            let fade = Pass {
                viewport: gl.get_uniform_location(solid_program, "u_viewport"),
                origin: gl.get_uniform_location(solid_program, "u_origin"),
                program: solid_program,
                vertex_array: gl.create_vertex_array().map_err(|e| anyhow!(e))?,
                buffer: gl.create_buffer().map_err(|e| anyhow!(e))?,
            };
            gl.bind_vertex_array(Some(fade.vertex_array));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(fade.buffer));
            attribute(&gl, solid_program, "a_position", 2, SOLID_STRIDE, 0);
            attribute(&gl, solid_program, "a_color", 3, SOLID_STRIDE, 2 * 4);

            let layer_solid = solid_pass(&gl, solid_program)?;
            let layer_glyph = textured_pass(&gl, glyph_program)?;
            let layer_color = textured_pass(&gl, color_program)?;
            let layer_image = textured_pass(&gl, color_program)?;
            let trail = trail_pass(&gl, trail_program)?;
            let copy = textured_pass(&gl, copy_program)?;

            let mask_atlas = atlas_texture(&gl, glow::RED, glow::R8 as i32)?;
            let color_atlas = atlas_texture(&gl, glow::RGBA, glow::RGBA8 as i32)?;

            gl.bind_vertex_array(None);
            gl.disable(glow::DEPTH_TEST);
            gl.enable(glow::BLEND);
            premultiplied_blending(&gl);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);

            Ok(Self {
                gl,
                solid,
                glyph,
                color,
                image,
                fade,
                layer_solid,
                layer_glyph,
                layer_color,
                layer_image,
                trail,
                copy,
                background: None,
                swipe: None,
                tabs: HashMap::new(),
                layer_vertices: Vec::new(),
                mask_atlas,
                color_atlas,
                pane_atlases: Vec::new(),
                pictures: HashMap::new(),
                images: HashMap::new(),
                image_vertices: Vec::new(),
                image_batches: Vec::new(),
                #[cfg(test)]
                image_syncs: 0,
                #[cfg(test)]
                image_uploads: 0,
                solid_rows: RowVertices::new(SOLID_STRIDE),
                glyph_rows: RowVertices::new(GLYPH_STRIDE),
                color_rows: RowVertices::new(GLYPH_STRIDE),
                row_scratch: Vec::new(),
                retained: None,
            })
        }
    }

    pub fn draw_retained(
        &mut self,
        scene: &RetainedScene,
        atlases: Atlases<'_>,
        target: (u32, u32),
        frame: Frame<'_>,
    ) {
        upload_atlas(&self.gl, &mut self.mask_atlas, atlases.mask);
        upload_atlas(&self.gl, &mut self.color_atlas, atlases.color);

        self.upload_pane_atlases(frame.panes.map_or(&[], |panes| &panes.atlases));
        self.sync_pictures(frame.pictures);

        let scene_changed = self.retained != Some(scene.identity());
        let everything = scene_changed || scene.rebuilt_everything();
        self.retained = Some(scene.identity());
        if scene_changed || scene.replaced_images() {
            self.sync_images(scene.all_images(), scene.resident_images());
            self.sync_image_vertices(scene.images());
        }
        let frame = Frame {
            layer: frame.layer.filter(|layer| !layer.is_empty()),
            ..frame
        };
        let (rows, rebuilt) = (scene.rows(), scene.rebuilt_rows());
        let mask = (atlases.mask.width(), atlases.mask.height());
        let color = (atlases.color.width(), atlases.color.height());

        let changes = RowChanges {
            rows,
            rebuilt,
            everything,
        };
        sync_rows(
            &self.gl,
            &self.solid,
            &mut self.solid_rows,
            &mut self.row_scratch,
            RowChanges {
                rebuilt: scene.rebuilt_solid_rows(),
                ..changes
            },
            (0, 0),
            |row, out| push_solid_vertices(out, &row.rects),
        );
        sync_rows(
            &self.gl,
            &self.glyph,
            &mut self.glyph_rows,
            &mut self.row_scratch,
            changes,
            mask,
            |row, out| push_glyph_vertices(out, &row.glyphs, atlases.mask),
        );
        sync_rows(
            &self.gl,
            &self.color,
            &mut self.color_rows,
            &mut self.row_scratch,
            changes,
            color,
            |row, out| push_glyph_vertices(out, &row.color_glyphs, atlases.color),
        );

        let transparency = scene.transparency();
        self.clear_target(scene.clear(), transparency.clear_alpha(), target);
        let viewport = (target.0 as f32, target.1 as f32);
        let origin = (frame.origin.0 as f32, frame.origin.1 as f32);
        unsafe {
            if frame.background && transparency.see_through_background() {
                self.draw_background(transparency.opacity, viewport);
            }
            if !frame.margins.is_empty() {
                let mut margins = Vec::with_capacity(
                    frame.margins.len() * VERTICES_PER_QUAD * SOLID_STRIDE as usize / 4,
                );
                push_solid_vertices(&mut margins, frame.margins);
                draw_pass(
                    &self.gl,
                    &self.fade,
                    &margins,
                    SOLID_STRIDE,
                    viewport,
                    origin,
                );
            }
            match frame.band {
                Some(band) => {
                    let target_height = target.1 as i32;
                    let band_bottom = (band.height as i32).clamp(0, target_height);
                    self.gl.enable(glow::SCISSOR_TEST);
                    // Whole cells are drawn together. Rows closer than that take a pass each.
                    let whole = band.pitch == band.cell;
                    let (passes, rows) = if whole {
                        (1, band.rows)
                    } else {
                        (band.rows, 1)
                    };
                    // If the grid follows whole cells without a gap, its first row and the last one
                    // of the band can reach into each other, as any two rows.
                    let next = usize::from(whole && band.height == band.rows * band.cell);
                    for row in 0..passes {
                        let top = band.origin.1 + (row * band.pitch) as i32;
                        let bottom = top + (rows * band.pitch) as i32;
                        let top = top.clamp(0, target_height);
                        let bottom = bottom.clamp(top, target_height);
                        // GL scissor boxes count rows from the bottom of the target.
                        self.gl
                            .scissor(0, target_height - bottom, target.0 as i32, bottom - top);
                        let (x, y) = (band.origin.0, band.grid_y(row));
                        // A centred title reaches into the next row, which draws that part itself.
                        self.draw_grid(
                            row as usize..(row + rows) as usize + next,
                            frame,
                            (top, bottom),
                            &atlases,
                            viewport,
                            (x, y),
                        );
                        self.gl.enable(glow::SCISSOR_TEST);
                        // A title that moves out of whole cells shows in the pixels left over
                        // beside them.
                        let beside = [(0, top), (bottom, band_bottom)].into_iter();
                        for (top, bottom) in beside.filter(|(top, end)| whole && top < end) {
                            self.gl.scissor(
                                0,
                                target_height - bottom,
                                target.0 as i32,
                                bottom - top,
                            );
                            self.draw_cells(0..rows as usize, viewport, (x as f32, y as f32));
                        }
                    }
                    self.gl
                        .scissor(0, 0, target.0 as i32, target_height - band_bottom);
                    // Without the band's rows that are elsewhere in it: what a centred title moves
                    // out of the last one would show at the top of the grid.
                    self.draw_grid(
                        (band.rows as usize).saturating_sub(next)..usize::MAX,
                        frame,
                        (band_bottom, target_height),
                        &atlases,
                        viewport,
                        frame.origin,
                    );
                    self.gl.disable(glow::SCISSOR_TEST);
                },
                None => {
                    self.draw_grid(
                        0..usize::MAX,
                        frame,
                        (0, target.1 as i32),
                        &atlases,
                        viewport,
                        frame.origin,
                    );
                },
            }
            self.draw_bars(frame.panes, viewport);
            self.draw_pictures(frame, viewport);
            if let Some(focus) = frame.focus {
                self.draw_overlay(focus, &atlases, viewport, origin);
            }
            if let Some(splash) = frame.splash {
                self.draw_overlay(splash, &atlases, viewport, origin);
            }
            if let Some(opacity) = transparency.fade() {
                self.fade_everything(opacity, viewport);
                if frame.background {
                    self.draw_background(opacity, viewport);
                }
            }
            if let Some(notice) = frame.notice {
                let (x, y) = frame.band.map_or(frame.origin, Band::notice_origin);
                self.draw_overlay(notice, &atlases, viewport, (x as f32, y as f32));
            }
            self.gl.bind_vertex_array(None);
        }
    }

    /// Draws what the rows themselves consist of, without images and anything else over the grid.
    unsafe fn draw_cells(&mut self, rows: Range<usize>, viewport: (f32, f32), origin: (f32, f32)) {
        unsafe {
            self.gl.active_texture(glow::TEXTURE0);
            draw_rows(
                &self.gl,
                &self.solid,
                &self.solid_rows,
                rows.clone(),
                viewport,
                origin,
            );
            self.gl
                .bind_texture(glow::TEXTURE_2D, Some(self.mask_atlas.texture));
            draw_rows(
                &self.gl,
                &self.glyph,
                &self.glyph_rows,
                rows.clone(),
                viewport,
                origin,
            );
            self.gl
                .bind_texture(glow::TEXTURE_2D, Some(self.color_atlas.texture));
            draw_rows(
                &self.gl,
                &self.color,
                &self.color_rows,
                rows,
                viewport,
                origin,
            );
        }
    }

    /// Draws these rows of the grid, the scroll layer, images and the cursor trail with the grid
    /// at `origin`.
    unsafe fn draw_grid(
        &mut self,
        rows: Range<usize>,
        frame: Frame<'_>,
        clip: (i32, i32),
        atlases: &Atlases<'_>,
        viewport: (f32, f32),
        at: (i32, i32),
    ) {
        let layer = frame.layer;
        let origin = (at.0 as f32, at.1 as f32);
        let mut paint = PanePaint::Both;
        unsafe {
            self.gl.active_texture(glow::TEXTURE0);
            self.draw_images(viewport, origin, ImageDepth::BelowBackground);
            if let Some(layer) = layer {
                self.draw_layer_images(
                    &layer.images,
                    viewport,
                    origin,
                    ImageDepth::BelowBackground,
                );
            }
            draw_rows(
                &self.gl,
                &self.solid,
                &self.solid_rows,
                rows.clone(),
                viewport,
                origin,
            );
            if let Some(layer) = layer {
                self.layer_vertices.clear();
                push_solid_vertices(&mut self.layer_vertices, &layer.rects);
                draw_pass(
                    &self.gl,
                    &self.layer_solid,
                    &self.layer_vertices,
                    SOLID_STRIDE,
                    viewport,
                    origin,
                );
            }
            self.gl.active_texture(glow::TEXTURE0);
            self.draw_images(viewport, origin, ImageDepth::BelowText);
            if let Some(layer) = layer {
                self.draw_layer_images(&layer.images, viewport, origin, ImageDepth::BelowText);
            }
            if let Some(trail) = frame.trail.filter(|trail| !trail.is_empty()) {
                // Paint the sweep once, above every background and below every glyph.
                if let Some(panes) = frame.panes {
                    self.draw_panes(panes, PanePaint::Background, viewport, at, clip);
                    paint = PanePaint::Glyphs;
                    self.gl.enable(glow::SCISSOR_TEST);
                    self.gl.scissor(
                        0,
                        viewport.1 as i32 - clip.1,
                        viewport.0 as i32,
                        clip.1 - clip.0,
                    );
                }
                self.layer_vertices.clear();
                push_trail_vertices(&mut self.layer_vertices, trail);
                draw_pass(
                    &self.gl,
                    &self.trail,
                    &self.layer_vertices,
                    TRAIL_STRIDE,
                    viewport,
                    origin,
                );
            }
            self.gl
                .bind_texture(glow::TEXTURE_2D, Some(self.mask_atlas.texture));
            draw_rows(
                &self.gl,
                &self.glyph,
                &self.glyph_rows,
                rows.clone(),
                viewport,
                origin,
            );
            if let Some(layer) = layer {
                self.layer_vertices.clear();
                push_glyph_vertices(&mut self.layer_vertices, &layer.glyphs, atlases.mask);
                draw_pass(
                    &self.gl,
                    &self.layer_glyph,
                    &self.layer_vertices,
                    GLYPH_STRIDE,
                    viewport,
                    origin,
                );
            }
            self.gl
                .bind_texture(glow::TEXTURE_2D, Some(self.color_atlas.texture));
            draw_rows(
                &self.gl,
                &self.color,
                &self.color_rows,
                rows.clone(),
                viewport,
                origin,
            );
            if let Some(layer) = layer {
                self.layer_vertices.clear();
                push_glyph_vertices(&mut self.layer_vertices, &layer.color_glyphs, atlases.color);
                draw_pass(
                    &self.gl,
                    &self.layer_color,
                    &self.layer_vertices,
                    GLYPH_STRIDE,
                    viewport,
                    origin,
                );
            }
            self.draw_images(viewport, origin, ImageDepth::AboveText);
            if let Some(layer) = layer {
                self.draw_layer_images(&layer.images, viewport, origin, ImageDepth::AboveText);
            }
            if let Some(panes) = frame.panes {
                self.draw_panes(panes, paint, viewport, at, clip);
            }
        }
    }

    /// Keep one pair of textures for each text size on screen. A pane whose textures cannot be
    /// made is drawn without its glyphs.
    fn upload_pane_atlases(&mut self, atlases: &[Atlases<'_>]) {
        for (mask, color) in self
            .pane_atlases
            .drain(atlases.len().min(self.pane_atlases.len())..)
        {
            unsafe {
                self.gl.delete_texture(mask.texture);
                self.gl.delete_texture(color.texture);
            }
        }
        while self.pane_atlases.len() < atlases.len() {
            let pair = unsafe {
                atlas_texture(&self.gl, glow::RED, glow::R8 as i32).and_then(|mask| {
                    match atlas_texture(&self.gl, glow::RGBA, glow::RGBA8 as i32) {
                        Ok(color) => Ok((mask, color)),
                        Err(error) => {
                            self.gl.delete_texture(mask.texture);
                            Err(error)
                        },
                    }
                })
            };
            match pair {
                Ok(pair) => self.pane_atlases.push(pair),
                Err(error) => {
                    log::error!("no texture for the glyphs of a pane's text size: {error:#}");
                    break;
                },
            }
        }
        for ((mask, color), atlases) in self.pane_atlases.iter_mut().zip(atlases) {
            upload_atlas(&self.gl, mask, atlases.mask);
            upload_atlas(&self.gl, color, atlases.color);
        }
    }

    /// Draws each pane's own cells inside its visible regions, for the base grid at `origin` and
    /// between the target rows `clip`. Leaves the scissor test disabled.
    unsafe fn draw_panes(
        &mut self,
        panes: &PanePass<'_>,
        paint: PanePaint,
        viewport: (f32, f32),
        origin: (i32, i32),
        clip: (i32, i32),
    ) {
        let target = PixelRect {
            left: 0,
            top: clip.0,
            right: viewport.0 as i32,
            bottom: clip.1,
        };
        unsafe {
            for pane in panes.layers.iter().filter(|pane| pane.bar.is_none()) {
                let at = (
                    (origin.0 + pane.origin.0) as f32,
                    (origin.1 + pane.origin.1) as f32,
                );
                for region in &pane.regions {
                    let Some(region) = (PixelRect {
                        left: region.left + origin.0,
                        top: region.top + origin.1,
                        right: region.right + origin.0,
                        bottom: region.bottom + origin.1,
                    })
                    .intersection(&target) else {
                        continue;
                    };
                    self.gl.enable(glow::SCISSOR_TEST);
                    self.scissor(region, viewport);
                    if paint != PanePaint::Glyphs {
                        self.draw_pane_background(&pane.fill, pane.rows, viewport, at);
                    }
                    if paint != PanePaint::Background {
                        self.draw_pane_glyphs(
                            pane.atlas,
                            pane.rows,
                            panes.atlases.get(pane.atlas),
                            viewport,
                            at,
                        );
                    }
                }
            }
            self.gl.disable(glow::SCISSOR_TEST);
        }
    }

    /// Draws the rows of bars and pane titles where the window placed them, whatever the frame's rows do.
    unsafe fn draw_bars(&mut self, panes: Option<&PanePass<'_>>, viewport: (f32, f32)) {
        let Some(panes) = panes else { return };
        let target = PixelRect {
            left: 0,
            top: 0,
            right: viewport.0 as i32,
            bottom: viewport.1 as i32,
        };
        unsafe {
            for (pane, bar) in panes
                .layers
                .iter()
                .filter_map(|pane| Some((pane, pane.bar.as_ref()?)))
            {
                for (part, region) in bar
                    .parts
                    .iter()
                    .flat_map(|part| part.regions.iter().map(move |region| (part, region)))
                {
                    let Some(region) = region.intersection(&target) else {
                        continue;
                    };
                    let left = bar.left as f32;
                    self.gl.enable(glow::SCISSOR_TEST);
                    self.scissor(region, viewport);
                    let atlases = panes.atlases.get(pane.atlas);
                    self.draw_pane_cells(
                        pane.atlas,
                        &pane.fill,
                        &[],
                        atlases,
                        viewport,
                        (left, 0.0),
                    );
                    // Whole cells are drawn together, and what reaches out of them shows in the
                    // pixels left over beside them. Rows closer than that take a pass each.
                    let count = part.rows.len() as i32;
                    let whole = part.pitch == bar.cell;
                    let (passes, rows) = if whole { (1, count) } else { (count, 1) };
                    for pass in 0..passes {
                        let top = part.first + pass * part.pitch as i32;
                        let slot = if whole {
                            region
                        } else {
                            PixelRect {
                                top,
                                bottom: top + part.pitch as i32,
                                ..region
                            }
                        };
                        let Some(slot) = slot.intersection(&region) else {
                            continue;
                        };
                        self.scissor(slot, viewport);
                        let row = part.rows.start as i32 + pass;
                        let y = top - part.crop as i32 - row * bar.cell as i32;
                        // Only the rows that show here: a multisampled target can let the edge
                        // of a row beyond the scissor box through.
                        let shown = row as usize..((row + rows) as usize).min(pane.rows.len());
                        self.draw_pane_cells(
                            pane.atlas,
                            &[],
                            pane.rows.get(shown).unwrap_or_default(),
                            atlases,
                            viewport,
                            (left, y as f32),
                        );
                    }
                    if !pane.lines.is_empty() {
                        self.scissor(region, viewport);
                        self.draw_pane_cells(
                            pane.atlas,
                            &pane.lines,
                            &[],
                            atlases,
                            viewport,
                            (left, 0.0),
                        );
                    }
                }
            }
            self.gl.disable(glow::SCISSOR_TEST);
        }
    }

    unsafe fn scissor(&self, area: PixelRect, viewport: (f32, f32)) {
        unsafe {
            // GL scissor boxes count rows from the bottom of the target.
            self.gl.scissor(
                area.left,
                viewport.1 as i32 - area.bottom,
                area.right - area.left,
                area.bottom - area.top,
            );
        }
    }

    unsafe fn draw_pane_cells(
        &mut self,
        atlas: usize,
        fill: &[crate::render::scene::Rect],
        rows: &[crate::render::scene::RowScene],
        atlases: Option<&Atlases<'_>>,
        viewport: (f32, f32),
        origin: (f32, f32),
    ) {
        unsafe {
            self.draw_pane_background(fill, rows, viewport, origin);
            self.draw_pane_glyphs(atlas, rows, atlases, viewport, origin);
        }
    }

    unsafe fn draw_pane_background(
        &mut self,
        fill: &[crate::render::scene::Rect],
        rows: &[crate::render::scene::RowScene],
        viewport: (f32, f32),
        origin: (f32, f32),
    ) {
        unsafe {
            self.gl.active_texture(glow::TEXTURE0);
            self.layer_vertices.clear();
            push_solid_vertices(&mut self.layer_vertices, fill);
            for row in rows {
                push_solid_vertices(&mut self.layer_vertices, &row.rects);
            }
            draw_pass(
                &self.gl,
                &self.layer_solid,
                &self.layer_vertices,
                SOLID_STRIDE,
                viewport,
                origin,
            );
        }
    }

    unsafe fn draw_pane_glyphs(
        &mut self,
        atlas: usize,
        rows: &[crate::render::scene::RowScene],
        atlases: Option<&Atlases<'_>>,
        viewport: (f32, f32),
        origin: (f32, f32),
    ) {
        let textures = self
            .pane_atlases
            .get(atlas)
            .map(|(mask, color)| (mask.texture, color.texture));
        unsafe {
            self.gl.active_texture(glow::TEXTURE0);
            let Some((atlases, (mask, color))) = atlases.zip(textures) else {
                return;
            };
            self.layer_vertices.clear();
            for row in rows {
                push_glyph_vertices(&mut self.layer_vertices, &row.glyphs, atlases.mask);
            }
            self.gl.bind_texture(glow::TEXTURE_2D, Some(mask));
            draw_pass(
                &self.gl,
                &self.layer_glyph,
                &self.layer_vertices,
                GLYPH_STRIDE,
                viewport,
                origin,
            );
            self.layer_vertices.clear();
            for row in rows {
                push_glyph_vertices(&mut self.layer_vertices, &row.color_glyphs, atlases.color);
            }
            self.gl.bind_texture(glow::TEXTURE_2D, Some(color));
            draw_pass(
                &self.gl,
                &self.layer_color,
                &self.layer_vertices,
                GLYPH_STRIDE,
                viewport,
                origin,
            );
        }
    }

    unsafe fn draw_overlay(
        &mut self,
        overlay: &crate::render::scene::RowScene,
        atlases: &Atlases<'_>,
        viewport: (f32, f32),
        origin: (f32, f32),
    ) {
        unsafe {
            self.layer_vertices.clear();
            push_solid_vertices(&mut self.layer_vertices, &overlay.rects);
            draw_pass(
                &self.gl,
                &self.layer_solid,
                &self.layer_vertices,
                SOLID_STRIDE,
                viewport,
                origin,
            );
            self.layer_vertices.clear();
            push_glyph_vertices(&mut self.layer_vertices, &overlay.glyphs, atlases.mask);
            self.gl
                .bind_texture(glow::TEXTURE_2D, Some(self.mask_atlas.texture));
            draw_pass(
                &self.gl,
                &self.layer_glyph,
                &self.layer_vertices,
                GLYPH_STRIDE,
                viewport,
                origin,
            );
            self.layer_vertices.clear();
            push_glyph_vertices(
                &mut self.layer_vertices,
                &overlay.color_glyphs,
                atlases.color,
            );
            self.gl
                .bind_texture(glow::TEXTURE_2D, Some(self.color_atlas.texture));
            draw_pass(
                &self.gl,
                &self.layer_color,
                &self.layer_vertices,
                GLYPH_STRIDE,
                viewport,
                origin,
            );
        }
    }

    unsafe fn fade_everything(&self, opacity: f32, viewport: (f32, f32)) {
        unsafe {
            let (width, height) = viewport;
            let mut vertices = Vec::with_capacity(VERTICES_PER_QUAD * SOLID_STRIDE as usize / 4);
            for (x, y) in quad_corners(0.0, 0.0, width, height) {
                vertices.extend_from_slice(&[x, y, 0.0, 0.0, 0.0]);
            }
            self.gl.blend_color(0.0, 0.0, 0.0, opacity);
            self.gl.blend_func_separate(
                glow::ZERO,
                glow::CONSTANT_ALPHA,
                glow::ZERO,
                glow::CONSTANT_ALPHA,
            );
            draw_pass(
                &self.gl,
                &self.fade,
                &vertices,
                SOLID_STRIDE,
                viewport,
                (0.0, 0.0),
            );
            premultiplied_blending(&self.gl);
        }
    }

    fn clear_target(&self, clear: crate::emulation::color::Srgb, alpha: f32, target: (u32, u32)) {
        let [red, green, blue] = clear;
        unsafe {
            self.gl.viewport(0, 0, target.0 as i32, target.1 as i32);
            self.gl.clear_color(
                red as f32 / 255.0 * alpha,
                green as f32 / 255.0 * alpha,
                blue as f32 / 255.0 * alpha,
                alpha,
            );
            self.gl.clear(glow::COLOR_BUFFER_BIT);
        }
    }

    unsafe fn draw_images(&mut self, viewport: (f32, f32), origin: (f32, f32), depth: ImageDepth) {
        unsafe {
            if !self.image_batches.iter().any(|batch| batch.depth == depth) {
                return;
            }
            self.gl.use_program(Some(self.image.program));
            self.gl
                .uniform_2_f32(self.image.viewport.as_ref(), viewport.0, viewport.1);
            self.gl
                .uniform_2_f32(self.image.origin.as_ref(), origin.0, origin.1);
            self.gl.bind_vertex_array(Some(self.image.vertex_array));
            self.gl
                .bind_buffer(glow::ARRAY_BUFFER, Some(self.image.buffer));
            for batch in &self.image_batches {
                if batch.depth != depth || batch.count == 0 {
                    continue;
                }
                let Some(image) = self.images.get(&batch.key) else {
                    continue;
                };
                self.gl.bind_texture(glow::TEXTURE_2D, Some(image.texture));
                self.gl
                    .draw_arrays(glow::TRIANGLES, batch.first, batch.count);
            }
        }
    }

    unsafe fn draw_layer_images(
        &mut self,
        images: &[ImageQuad],
        viewport: (f32, f32),
        origin: (f32, f32),
        depth: ImageDepth,
    ) {
        unsafe {
            for quad in images {
                if ImageDepth::for_z(quad.z) != depth {
                    continue;
                }
                let Some(texture) = self.images.get(&quad.key).map(|image| image.texture) else {
                    continue;
                };
                self.layer_vertices.clear();
                push_image_vertices(&mut self.layer_vertices, quad);
                self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                draw_pass(
                    &self.gl,
                    &self.layer_image,
                    &self.layer_vertices,
                    GLYPH_STRIDE,
                    viewport,
                    origin,
                );
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod test_helpers;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod row_buffers;

#[cfg(all(test, target_os = "linux"))]
pub(crate) mod gpu_tests;
