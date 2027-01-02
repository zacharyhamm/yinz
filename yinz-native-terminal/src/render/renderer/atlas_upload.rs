use crate::render::atlas::GlyphAtlas;
use crate::render::gl::{Gl, PixelFormat};
use anyhow::Result;

pub(super) struct AtlasTexture {
    pub(super) texture: glow::Texture,
    pub(super) size: (u32, u32),
    pub(super) uploaded: Option<crate::render::atlas::AtlasStamp>,
    pub(super) format: PixelFormat,
}

pub(super) fn atlas_texture(gl: &Gl, format: PixelFormat) -> Result<AtlasTexture> {
    let texture = gl.create_texture()?;
    gl.bind_texture(glow::TEXTURE_2D, Some(texture));
    for (parameter, value) in [
        (glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32),
        (glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32),
        (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32),
        (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32),
    ] {
        gl.tex_parameter_i32(glow::TEXTURE_2D, parameter, value);
    }

    Ok(AtlasTexture {
        texture,
        size: (0, 0),
        uploaded: None,
        format,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AtlasUpload {
    Nothing,
    Rows { top: u32, bottom: u32 },
    Whole,
}

pub(super) fn plan_atlas_upload(
    uploaded: Option<crate::render::atlas::AtlasStamp>,
    uploaded_size: (u32, u32),
    atlas: &GlyphAtlas,
) -> AtlasUpload {
    let size = (atlas.width(), atlas.height());
    if size.1 == 0 {
        return AtlasUpload::Nothing;
    }
    let Some(uploaded) = uploaded else {
        return AtlasUpload::Whole;
    };
    if size != uploaded_size || uploaded.identity != atlas.stamp().identity {
        return AtlasUpload::Whole;
    }
    let revision = uploaded.revision;
    if revision == atlas.revision() {
        return AtlasUpload::Nothing;
    }
    match atlas.dirty_rows_since(revision) {
        Some((top, bottom)) if bottom > top => AtlasUpload::Rows { top, bottom },
        Some(_) => AtlasUpload::Nothing,
        None => AtlasUpload::Rows {
            top: 0,
            bottom: size.1,
        },
    }
}

pub(super) fn upload_atlas(gl: &Gl, target: &mut AtlasTexture, atlas: &GlyphAtlas) {
    let size = (atlas.width(), atlas.height());
    let plan = plan_atlas_upload(target.uploaded, target.size, atlas);
    let uploaded = match plan {
        AtlasUpload::Nothing => Ok(()),
        AtlasUpload::Rows { top, bottom } => {
            gl.bind_texture(glow::TEXTURE_2D, Some(target.texture));
            let row_bytes = (size.0 * atlas.channels()) as usize;
            let rows = &atlas.coverage()[top as usize * row_bytes..bottom as usize * row_bytes];
            gl.texture_rows(target.format, size.0, top..bottom, rows)
        },
        AtlasUpload::Whole => {
            gl.bind_texture(glow::TEXTURE_2D, Some(target.texture));
            gl.texture_image(target.format, size, Some(atlas.coverage()))
        },
    };
    if let Err(error) = uploaded {
        log::error!("upload glyphs to the GPU: {error:#}");
    }
    target.size = size;
    target.uploaded = Some(atlas.stamp());
}
