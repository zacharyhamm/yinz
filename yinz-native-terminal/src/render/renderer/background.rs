//! The image behind a see-through scene.

use super::vertices::quad_corners;
use super::{
    programs::{draw_pass, premultiplied_blending},
    Renderer, GLYPH_STRIDE,
};
use crate::render::image_io::Image;
use anyhow::{anyhow, Result};
use glow::HasContext;

pub(super) struct Background {
    texture: glow::Texture,
    size: (u32, u32),
}

/// The part of an image that covers a target without distortion, as the texture coordinates of
/// its left, top, right and bottom edge. What does not fit is cut off evenly on both sides.
pub(super) fn cover(image: (u32, u32), target: (f32, f32)) -> [f32; 4] {
    let (across, down) = (target.0 / image.0 as f32, target.1 / image.1 as f32);
    let scale = across.max(down);
    let (left, top) = ((1.0 - across / scale) / 2.0, (1.0 - down / scale) / 2.0);
    [left, top, 1.0 - left, 1.0 - top]
}

impl Renderer {
    /// Keep `image` for the frames with [`super::Frame::background`], instead of the last one.
    pub fn set_background(&mut self, image: Option<&Image>) -> Result<()> {
        if let Some(previous) = self.background.take() {
            unsafe { self.gl.delete_texture(previous.texture) };
        }
        let Some(image) = image else { return Ok(()) };
        unsafe {
            let limit = self.gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE);
            if image.width.max(image.height) as i32 > limit {
                return Err(anyhow!(
                    "the image is larger than a texture of {limit} pixels"
                ));
            }
            // GL error flags persist across calls. Isolate this upload from earlier draws.
            while self.gl.get_error() != glow::NO_ERROR {}
            let texture = self.gl.create_texture().map_err(|e| anyhow!(e))?;
            self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            for (parameter, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR as i32),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32),
            ] {
                self.gl
                    .tex_parameter_i32(glow::TEXTURE_2D, parameter, value);
            }
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                image.width as i32,
                image.height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&image.pixels)),
            );
            let mut error = self.gl.get_error();
            if error == glow::NO_ERROR {
                self.gl.generate_mipmap(glow::TEXTURE_2D);
                error = self.gl.get_error();
            }
            if error != glow::NO_ERROR {
                self.gl.delete_texture(texture);
                return Err(anyhow!(
                    "background texture upload failed (GL error {error:#x})"
                ));
            }
            self.background = Some(Background {
                texture,
                size: (image.width, image.height),
            });
        }
        Ok(())
    }

    /// Add the image to a target whose pixels are already faded to `opacity`. It fills in the
    /// rest, whether or not the target keeps an alpha channel.
    pub(super) unsafe fn draw_background(&self, opacity: f32, viewport: (f32, f32)) {
        let Some(background) = &self.background else {
            return;
        };
        let [left, top, right, bottom] = cover(background.size, viewport);
        let vertices: Vec<f32> = quad_corners(0.0, 0.0, viewport.0, viewport.1)
            .into_iter()
            .zip(quad_corners(left, top, right, bottom))
            .flat_map(|((x, y), (u, v))| [x, y, u, v, 1.0, 1.0, 1.0])
            .collect();
        unsafe {
            self.gl.active_texture(glow::TEXTURE0);
            self.gl
                .bind_texture(glow::TEXTURE_2D, Some(background.texture));
            self.gl.blend_color(0.0, 0.0, 0.0, 1.0 - opacity);
            self.gl.blend_func_separate(
                glow::CONSTANT_ALPHA,
                glow::ONE,
                glow::CONSTANT_ALPHA,
                glow::ONE,
            );
            draw_pass(
                &self.gl,
                &self.layer_image,
                &vertices,
                GLYPH_STRIDE,
                viewport,
                (0.0, 0.0),
            );
            premultiplied_blending(&self.gl);
        }
    }
}
