use crate::render::renderer::bytemuck_cast;
use crate::render::renderer::push_image_vertices;
use crate::render::renderer::Renderer;
use crate::render::renderer::GLYPH_STRIDE;
use crate::render::scene::{ImageKey, ImageQuad};
use anyhow::{anyhow, Result};
use glow::HasContext;
use std::collections::HashMap;

pub(super) struct ImageTexture {
    pub(super) texture: glow::Texture,
    pub(super) revision: u64,
    size: (u32, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ImageDepth {
    BelowBackground,
    BelowText,
    AboveText,
}

impl ImageDepth {
    pub(super) fn for_z(z: i32) -> Self {
        if z < -1073741824 {
            Self::BelowBackground
        } else if z < 0 {
            Self::BelowText
        } else {
            Self::AboveText
        }
    }
}

pub(super) struct ImageBatch {
    pub(super) key: ImageKey,
    pub(super) depth: ImageDepth,
    pub(super) first: i32,
    pub(super) count: i32,
}

impl Renderer {
    /// Image identifiers and revisions belong to a single server connection.
    pub fn clear_images(&mut self) {
        for (_, image) in self.images.drain() {
            unsafe { self.gl.delete_texture(image.texture) };
        }
        self.image_batches.clear();
        self.image_vertices.clear();
        // A refreshed scene may have no new image damage. Reinitialize its
        // textures and vertices on the next draw after a connection reset.
        self.retained = None;
    }

    pub(super) fn sync_image_vertices(&mut self, images: &[ImageQuad]) {
        #[cfg(test)]
        {
            self.image_syncs += 1;
        }
        let floats_per_vertex = GLYPH_STRIDE as usize / 4;
        self.image_vertices.clear();
        self.image_batches.clear();
        let mut start = 0usize;
        while start < images.len() {
            let (key, depth) = (images[start].key, ImageDepth::for_z(images[start].z));
            let first = (self.image_vertices.len() / floats_per_vertex) as i32;
            let mut end = start;
            while end < images.len()
                && images[end].key == key
                && ImageDepth::for_z(images[end].z) == depth
            {
                push_image_vertices(&mut self.image_vertices, &images[end]);
                end += 1;
            }
            self.image_batches.push(ImageBatch {
                key,
                depth,
                first,
                count: (self.image_vertices.len() / floats_per_vertex) as i32 - first,
            });
            start = end;
        }
        if self.image_vertices.is_empty() {
            return;
        }
        unsafe {
            self.gl.bind_vertex_array(Some(self.image.vertex_array));
            self.gl
                .bind_buffer(glow::ARRAY_BUFFER, Some(self.image.buffer));
            self.gl.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                bytemuck_cast(&self.image_vertices),
                glow::DYNAMIC_DRAW,
            );
            #[cfg(test)]
            {
                self.image_uploads += 1;
            }
        }
    }

    pub(super) fn sync_images(&mut self, images: &[ImageQuad], resident: &[ImageKey]) {
        // Replacement frames often retire a whole set of tiles and upload
        // matching sizes under new IDs. Reuse only storage retired on this pass.
        // A hidden but resident image must keep its pixels.
        let mut retired = HashMap::<_, Vec<_>>::new();
        for (_, image) in self
            .images
            .extract_if(|key, _| resident.binary_search(key).is_err())
        {
            retired.entry(image.size).or_default().push(image);
        }
        for quad in images {
            let current = self.images.get(&quad.key).map(|image| image.revision);
            if current == Some(quad.revision) {
                continue;
            }
            if let Some(old) = self.images.remove(&quad.key) {
                retired.entry(old.size).or_default().push(old);
            }
            let size = (quad.image.width, quad.image.height);
            if let Some(mut image) = retired.get_mut(&size).and_then(Vec::pop) {
                unsafe {
                    self.gl.bind_texture(glow::TEXTURE_2D, Some(image.texture));
                    self.gl.tex_sub_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        0,
                        0,
                        size.0 as i32,
                        size.1 as i32,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(Some(&quad.image.pixels)),
                    );
                }
                image.revision = quad.revision;
                self.images.insert(quad.key, image);
            } else {
                match self.upload_image(quad) {
                    Ok(image) => {
                        self.images.insert(quad.key, image);
                    },
                    Err(e) => report!("image upload failed: {}", e),
                }
            }
        }
        for image in retired.into_values().flatten() {
            unsafe { self.gl.delete_texture(image.texture) };
        }
    }

    pub(super) fn upload_image(&self, quad: &ImageQuad) -> Result<ImageTexture> {
        unsafe {
            let texture = self.gl.create_texture().map_err(|e| anyhow!(e))?;
            self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            for (parameter, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32),
                (glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32),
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
                quad.image.width as i32,
                quad.image.height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&quad.image.pixels)),
            );
            Ok(ImageTexture {
                texture,
                revision: quad.revision,
                size: (quad.image.width, quad.image.height),
            })
        }
    }
}
