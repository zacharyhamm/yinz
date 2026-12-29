//! Two whole frames side by side, for the slide between bookmarked sessions.
//!
//! Each session is drawn into its own texture, since the cells, panes, bars and scissor boxes of a
//! frame are all placed for a window it fills. The window then shows both textures, shifted.

use super::vertices::quad_corners;
use super::{programs::draw_pass, Renderer, GLYPH_STRIDE};
use anyhow::{anyhow, ensure, Result};
use glow::HasContext;

/// The session that a frame shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwipeSide {
    Outgoing,
    Incoming,
}

pub(super) struct SwipeTargets {
    outgoing: Target,
    incoming: Target,
    size: (u32, u32),
}

impl SwipeTargets {
    fn side(&self, side: SwipeSide) -> &Target {
        match side {
            SwipeSide::Outgoing => &self.outgoing,
            SwipeSide::Incoming => &self.incoming,
        }
    }
}

pub(super) struct Target {
    size: (u32, u32),
    framebuffer: glow::Framebuffer,
    texture: glow::Texture,
}

impl Target {
    unsafe fn new(gl: &glow::Context, size: (u32, u32)) -> Result<Self> {
        unsafe {
            let texture = super::atlas_texture(gl, glow::RGBA, glow::RGBA8 as i32)?.texture;
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                size.0 as i32,
                size.1 as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            let framebuffer = gl.create_framebuffer().map_err(|error| {
                gl.delete_texture(texture);
                anyhow!(error)
            })?;
            let target = Self {
                size,
                framebuffer,
                texture,
            };
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            if status != glow::FRAMEBUFFER_COMPLETE {
                target.delete(gl);
                return Err(anyhow!("incomplete swipe framebuffer: {status:#x}"));
            }
            Ok(target)
        }
    }

    unsafe fn delete(&self, gl: &glow::Context) {
        unsafe {
            gl.delete_framebuffer(self.framebuffer);
            gl.delete_texture(self.texture);
        }
    }
}

impl Renderer {
    /// Allocate both textures for a window of `size`, replacing those of an unfinished swipe.
    pub fn begin_swipe(&mut self, size: (u32, u32)) -> Result<()> {
        self.end_swipe();
        unsafe {
            let limit = self.gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE);
            ensure!(
                size.0.max(size.1) as i32 <= limit,
                "the window is larger than a texture of {limit} pixels"
            );
            let outgoing = Target::new(&self.gl, size)?;
            let incoming = match Target::new(&self.gl, size) {
                Ok(incoming) => incoming,
                Err(error) => {
                    outgoing.delete(&self.gl);
                    return Err(error);
                },
            };
            self.swipe = Some(SwipeTargets {
                outgoing,
                incoming,
                size,
            });
        }
        Ok(())
    }

    /// Free the textures, which are as large as the window.
    pub fn end_swipe(&mut self) {
        if let Some(SwipeTargets {
            outgoing, incoming, ..
        }) = self.swipe.take()
        {
            unsafe {
                outgoing.delete(&self.gl);
                incoming.delete(&self.gl);
            }
        }
    }

    /// Whether [`Self::begin_swipe`] made textures for a window of `size`.
    pub fn swipe_fits(&self, size: (u32, u32)) -> bool {
        self.swipe.as_ref().is_some_and(|swipe| swipe.size == size)
    }

    /// Send the following draws to one texture of the swipe, or with `None` to the window.
    pub fn draw_into(&self, side: Option<SwipeSide>) {
        let target = side.and_then(|side| Some(self.swipe.as_ref()?.side(side).framebuffer));
        unsafe { self.gl.bind_framebuffer(glow::FRAMEBUFFER, target) };
    }

    /// Fill the window with both textures, their left edges at these window columns.
    pub fn draw_swipe(&mut self, outgoing: i32, incoming: i32) {
        let Some(swipe) = &self.swipe else { return };
        self.copy_targets(
            swipe.size,
            [(&swipe.outgoing, outgoing), (&swipe.incoming, incoming)],
        );
    }

    pub(crate) fn retain_tabs(&mut self, recent: &[String], size: (u32, u32)) {
        self.tabs.retain(|id, target| {
            if size == target.size && recent.contains(id) {
                return true;
            }
            unsafe {
                target.delete(&self.gl);
            }
            false
        });
    }

    /// Render directly into an RGBA8 snapshot, falling back to the window on allocation failure.
    pub(crate) fn begin_tab(&mut self, id: &str, size: (u32, u32)) -> bool {
        unsafe {
            if !self.tabs.contains_key(id) {
                if size.0.max(size.1) > self.gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE) as u32 {
                    return false;
                }
                let Ok(target) = Target::new(&self.gl, size) else {
                    return false;
                };
                self.tabs.insert(id.to_owned(), target);
            }
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(self.tabs[id].framebuffer));
        }
        true
    }

    pub(crate) fn has_tab(&self, id: &str) -> bool {
        self.tabs.contains_key(id)
    }

    pub(crate) fn show_tab(&mut self, id: &str, indicator: &[crate::render::scene::Rect]) {
        let target = &self.tabs[id];
        self.copy_targets(target.size, [(target, 0)]);
        if !indicator.is_empty() {
            self.layer_vertices.clear();
            super::push_solid_vertices(&mut self.layer_vertices, indicator);
            unsafe {
                draw_pass(
                    &self.gl,
                    &self.layer_solid,
                    &self.layer_vertices,
                    super::SOLID_STRIDE,
                    (target.size.0 as f32, target.size.1 as f32),
                    (0.0, 0.0),
                );
                self.gl.bind_vertex_array(None);
            }
        }
    }

    fn copy_targets<'a>(
        &self,
        size: (u32, u32),
        targets: impl IntoIterator<Item = (&'a Target, i32)>,
    ) {
        let (width, height) = (size.0 as f32, size.1 as f32);
        // A texture's first row is the bottom one of the frame drawn into it.
        let vertices: Vec<f32> = quad_corners(0.0, 0.0, width, height)
            .into_iter()
            .zip(quad_corners(0.0, 1.0, 1.0, 0.0))
            .flat_map(|((x, y), (u, v))| [x, y, u, v, 1.0, 1.0, 1.0])
            .collect();
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.viewport(0, 0, size.0 as i32, size.1 as i32);
            // The textures hold finished, premultiplied pixels.
            self.gl.disable(glow::BLEND);
            self.gl.active_texture(glow::TEXTURE0);
            for (target, left) in targets {
                self.gl.bind_texture(glow::TEXTURE_2D, Some(target.texture));
                draw_pass(
                    &self.gl,
                    &self.copy,
                    &vertices,
                    GLYPH_STRIDE,
                    (width, height),
                    (left as f32, 0.0),
                );
            }
            self.gl.enable(glow::BLEND);
            self.gl.bind_vertex_array(None);
        }
    }
}
