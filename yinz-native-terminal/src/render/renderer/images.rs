use crate::render::gl::PixelFormat;
use crate::render::renderer::push_image_vertices;
use crate::render::renderer::Renderer;
use crate::render::renderer::GLYPH_STRIDE;
use crate::render::scene::{ImageKey, ImageQuad};
use anyhow::Result;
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
    fn image_filter(quad: &ImageQuad) -> i32 {
        if quad.display_size == (quad.image.width, quad.image.height) {
            glow::NEAREST as i32
        } else {
            // Sample at pixel centres, with the same edge clamp as the server rasterizer.
            glow::LINEAR as i32
        }
    }
    /// Image identifiers and revisions belong to a single server connection.
    pub fn clear_images(&mut self) {
        for (_, image) in self.images.drain() {
            self.gl.delete_texture(image.texture);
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
        self.gl
            .bind_vertices(&self.image.vertices)
            .write(&self.image_vertices);
        #[cfg(test)]
        {
            self.image_uploads += 1;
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
            let uploaded = match retired.get_mut(&size).and_then(Vec::pop) {
                Some(image) => self.replace_image(image, quad),
                None => self.upload_image(quad),
            };
            match uploaded {
                Ok(image) => {
                    self.images.insert(quad.key, image);
                },
                Err(e) => report!("image upload failed: {}", e),
            }
        }
        for image in retired.into_values().flatten() {
            self.gl.delete_texture(image.texture);
        }
    }

    /// Puts other pixels of the same size into a texture that nothing shows any more.
    fn replace_image(&self, mut image: ImageTexture, quad: &ImageQuad) -> Result<ImageTexture> {
        let (width, height) = image.size;
        self.gl.bind_texture(glow::TEXTURE_2D, Some(image.texture));
        self.gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MAG_FILTER,
            Self::image_filter(quad),
        );
        if let Err(error) =
            self.gl
                .texture_rows(PixelFormat::Rgba, width, 0..height, &quad.image.pixels)
        {
            self.gl.delete_texture(image.texture);
            return Err(error);
        }
        image.revision = quad.revision;
        Ok(image)
    }

    pub(super) fn upload_image(&self, quad: &ImageQuad) -> Result<ImageTexture> {
        let texture = self.gl.create_texture()?;
        self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        for (parameter, value) in [
            (glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32),
            (glow::TEXTURE_MAG_FILTER, Self::image_filter(quad)),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32),
        ] {
            self.gl
                .tex_parameter_i32(glow::TEXTURE_2D, parameter, value);
        }
        if let Err(error) = self.gl.texture_image(
            PixelFormat::Rgba,
            (quad.image.width, quad.image.height),
            Some(&quad.image.pixels),
        ) {
            self.gl.delete_texture(texture);
            return Err(error);
        }
        Ok(ImageTexture {
            texture,
            revision: quad.revision,
            size: (quad.image.width, quad.image.height),
        })
    }
}
