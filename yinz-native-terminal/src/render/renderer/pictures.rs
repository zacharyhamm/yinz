//! The pictures of apps, drawn over the cells of their panes (#1395).
//!
//! They are apart from the inline images, whose textures go with the scene that lists them.
use super::atlas_upload::atlas_texture;
use super::programs::draw_pass;
use super::vertices::quad_corners;
use super::{Band, Frame, Renderer, GLYPH_STRIDE};
use crate::render::gl::{Gl, PixelFormat};
use crate::render::scene::PixelRect;
use anyhow::{anyhow, Result};
use std::ops::Range;

/// A picture with one pixel for each pixel of a pane's content.
pub struct PanePicture<'a> {
    /// The same for every picture of one app.
    pub source: u64,
    /// Another one for each picture.
    pub revision: u64,
    pub size: (u32, u32),
    /// Rows from the top left corner. Each pixel is `0xAARRGGBB`, and its colours are already
    /// multiplied by its alpha.
    pub pixels: &'a [u32],
    /// Where the pane's content starts, from the base grid's origin.
    pub origin: (i32, i32),
    /// The visible parts of that content, from the base grid's origin.
    pub regions: Vec<PixelRect>,
}

pub(super) struct PictureTexture {
    /// `None` if there is no texture of this size, which was reported then.
    pub(super) texture: Option<glow::Texture>,
    size: (u32, u32),
    revision: u64,
}

impl Renderer {
    /// Keep a texture of each of these pictures, and no others.
    pub(super) fn sync_pictures(&mut self, pictures: &[PanePicture<'_>]) {
        let gl = &self.gl;
        self.pictures.retain(|source, kept| {
            let drawn = pictures.iter().any(|picture| picture.source == *source);
            if let Some(texture) = kept.texture.filter(|_| !drawn) {
                gl.delete_texture(texture);
            }
            drawn
        });
        for picture in pictures {
            let kept = self.pictures.get_mut(&picture.source);
            if let Some(kept) = kept.filter(|kept| kept.size == picture.size) {
                if kept.revision != picture.revision {
                    kept.revision = picture.revision;
                    if let Some(texture) = kept.texture
                        && let Err(error) = replace_pixels(gl, texture, picture)
                    {
                        log::error!("update the picture of an app: {error:#}");
                    }
                }
                continue;
            }
            let texture = upload(gl, picture);
            if let Err(error) = &texture {
                let (width, height) = picture.size;
                log::error!("no texture for an app of {width}x{height} pixels: {error:#}");
            }
            let replaced = self.pictures.insert(
                picture.source,
                PictureTexture {
                    texture: texture.ok(),
                    size: picture.size,
                    revision: picture.revision,
                },
            );
            if let Some(texture) = replaced.and_then(|replaced| replaced.texture) {
                gl.delete_texture(texture);
            }
        }
    }

    /// Draw each picture in the visible parts of its pane. Where rows of the pane are in the band,
    /// those of the picture follow them.
    pub(super) fn draw_pictures(&mut self, frame: Frame<'_>, viewport: (f32, f32)) {
        for picture in frame.pictures {
            let kept = self.pictures.get(&picture.source);
            let Some(texture) = kept.and_then(|kept| kept.texture) else {
                continue;
            };
            self.layer_vertices.clear();
            for (rows, grid) in grid_parts(frame.origin, frame.band) {
                let corner = (grid.0 + picture.origin.0, grid.1 + picture.origin.1);
                for region in &picture.regions {
                    let shown = PixelRect {
                        left: region.left + grid.0,
                        top: (region.top + grid.1).max(rows.start),
                        right: region.right + grid.0,
                        bottom: (region.bottom + grid.1).min(rows.end),
                    };
                    if !shown.is_empty() {
                        push_picture(&mut self.layer_vertices, shown, corner, picture.size);
                    }
                }
            }
            self.gl.active_texture(glow::TEXTURE0);
            self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            draw_pass(
                &self.gl,
                &self.copy,
                &self.layer_vertices,
                GLYPH_STRIDE,
                viewport,
                (0.0, 0.0),
            );
        }
    }
}

/// The window's rows that show the grid, each with the grid's origin there.
fn grid_parts(origin: (i32, i32), band: Option<Band>) -> Vec<(Range<i32>, (i32, i32))> {
    let Some(band) = band else {
        return vec![(i32::MIN..i32::MAX, origin)];
    };
    let in_band = (0..band.rows).map(|row| {
        let top = band.origin.1 + (row * band.pitch) as i32;
        let grid = (band.origin.0, band.grid_y(row));
        (top..top + band.pitch as i32, grid)
    });
    in_band
        .chain([(band.height as i32..i32::MAX, origin)])
        .collect()
}

/// The part of a picture that is at `shown` if its corner is at `corner`.
fn push_picture(vertices: &mut Vec<f32>, shown: PixelRect, corner: (i32, i32), size: (u32, u32)) {
    let (width, height) = (size.0 as f32, size.1 as f32);
    let u = |x: i32| (x - corner.0) as f32 / width;
    let v = |y: i32| (y - corner.1) as f32 / height;
    let places = quad_corners(
        shown.left as f32,
        shown.top as f32,
        shown.right as f32,
        shown.bottom as f32,
    );
    let texels = quad_corners(u(shown.left), v(shown.top), u(shown.right), v(shown.bottom));
    for ((x, y), (u, v)) in places.into_iter().zip(texels) {
        vertices.extend_from_slice(&[x, y, u, v, 1.0, 1.0, 1.0]);
    }
}

fn upload(gl: &Gl, picture: &PanePicture<'_>) -> Result<glow::Texture> {
    // GL error flags persist across calls. Isolate this upload from earlier draws.
    while gl.error() != glow::NO_ERROR {}
    let texture = atlas_texture(gl, PixelFormat::Rgba)?.texture;
    // The lowest byte of a pixel is its blue, where the texture has red.
    for (channel, source) in [
        (glow::TEXTURE_SWIZZLE_R, glow::BLUE),
        (glow::TEXTURE_SWIZZLE_B, glow::RED),
    ] {
        gl.tex_parameter_i32(glow::TEXTURE_2D, channel, source as i32);
    }
    let pixels = bytemuck::cast_slice(picture.pixels);
    let uploaded = gl
        .texture_image(PixelFormat::Rgba, picture.size, Some(pixels))
        .and_then(|()| match gl.error() {
            glow::NO_ERROR => Ok(texture),
            error => Err(anyhow!("GL error {error:#x}")),
        });
    if uploaded.is_err() {
        gl.delete_texture(texture);
    }
    uploaded
}

fn replace_pixels(gl: &Gl, texture: glow::Texture, picture: &PanePicture<'_>) -> Result<()> {
    gl.bind_texture(glow::TEXTURE_2D, Some(texture));
    let (width, height) = picture.size;
    let pixels = bytemuck::cast_slice(picture.pixels);
    gl.texture_rows(PixelFormat::Rgba, width, 0..height, pixels)
}
