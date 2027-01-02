use crate::text::font::WEIGHT_AXIS;
use anyhow::{anyhow, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use swash::{tag_from_bytes, FontRef, TableProvider};

pub(super) const STATIC_FACE: u16 = 0;

pub(super) fn font_file(path: &Path) -> Option<&'static [u8]> {
    static FILES: OnceLock<Mutex<HashMap<PathBuf, &'static [u8]>>> = OnceLock::new();
    let mut files = FILES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(data) = files.get(path) {
        return Some(*data);
    }
    let data = map_font_file(path)
        .map_err(|e| report!("failed to read the font {:?}: {}", path, e))
        .ok()?;
    files.insert(path.to_path_buf(), data);
    Some(data)
}

#[expect(unsafe_code, reason = "a mapped file can change under its slice")]
pub(super) fn map_font_file(path: &Path) -> std::io::Result<&'static [u8]> {
    if !safe_to_map(path) {
        return Ok(Box::leak(std::fs::read(path)?.into_boxed_slice()));
    }
    let file = std::fs::File::open(path)?;
    // SAFETY: the mapping is never unmapped, and this process cannot write to the file. The system
    // or an administrator can. Package managers replace a font file by renaming a new one over it,
    // which leaves the mapped one unchanged.
    match unsafe { memmap2::Mmap::map(&file) } {
        Ok(mapped) => Ok(&**Box::leak(Box::new(mapped))),
        Err(_) => Ok(Box::leak(std::fs::read(path)?.into_boxed_slice())),
    }
}

#[cfg(unix)]
pub(super) fn safe_to_map(path: &Path) -> bool {
    use nix::{errno::Errno, unistd::AccessFlags};
    // EINVAL is a path that no file can have.
    !matches!(
        nix::unistd::access(path, AccessFlags::W_OK),
        Ok(()) | Err(Errno::EINVAL)
    )
}

/// Windows keeps a mapped file from being overwritten, so a font installer could not update a
/// font while the app runs. Only the system's fonts, which Windows replaces only by servicing,
/// are mapped; the rest are read.
#[cfg(windows)]
pub(super) fn safe_to_map(path: &Path) -> bool {
    let Some(windows) = std::env::var_os("SystemRoot") else {
        return false;
    };
    let fonts = Path::new(&windows).join("Fonts");
    let folder = format!("{}\\", fonts.to_string_lossy().to_lowercase());
    path.to_string_lossy().to_lowercase().starts_with(&folder)
}

#[cfg(not(any(unix, windows)))]
pub(super) fn safe_to_map(_path: &Path) -> bool {
    true
}

pub(super) fn has_weight_axis(font: &FontRef<'_>) -> bool {
    font.variations()
        .find_by_tag(tag_from_bytes(WEIGHT_AXIS))
        .is_some()
}

pub(super) fn weight_coords(font: &FontRef<'_>, weight: u16) -> Vec<i16> {
    let variations = font.variations();
    let Some(axis) = variations.find_by_tag(tag_from_bytes(WEIGHT_AXIS)) else {
        return Vec::new();
    };
    let value = (weight as f32).clamp(axis.min_value(), axis.max_value());
    let coords: Vec<i16> = variations
        .normalized_coords([(tag_from_bytes(WEIGHT_AXIS), value)])
        .collect();
    if coords.iter().all(|coord| *coord == 0) {
        Vec::new()
    } else {
        coords
    }
}

/// Whether the rasterizer can draw this face's colors, not merely whether it declares some.
/// Taking a face it cannot draw would hide one that it can.
pub(super) fn is_color_capable(font: &FontRef<'static>) -> bool {
    let layered = font.color_palettes().count() > 0
        && font
            .table_by_tag(tag_from_bytes(b"COLR"))
            .is_some_and(has_flat_layers);
    layered || font.color_strikes().count() > 0
}

/// Whether this face declares colors, drawable or not. The outlines of one the rasterizer
/// cannot draw are usually empty, so it cannot stand in for a monochrome face either.
pub(super) fn declares_color(font: &FontRef<'static>) -> bool {
    font.color_palettes().count() > 0 || is_color_capable(font)
}

/// swash draws only the version 0 glyph records of a `COLR` table. A COLRv1 font usually has
/// none: its glyphs are paint graphs, behind offsets that version 0 does not define.
pub(super) fn has_flat_layers(colr: &[u8]) -> bool {
    matches!(colr, [_, _, high, low, ..] if u16::from_be_bytes([*high, *low]) > 0)
}

pub(super) fn face(data: &'static [u8], name: &str) -> Result<FontRef<'static>> {
    FontRef::from_index(data, 0).ok_or_else(|| anyhow!("embedded face {} failed to parse", name))
}

/// Compare the face actually adopted (including variable ranges), not the discovery request.
pub(super) fn face_mismatch(font: &FontRef<'_>, request: super::FaceRequest) -> Option<String> {
    let attributes = font.attributes();
    let actual_italic = !matches!(attributes.style(), swash::Style::Normal);
    let axis = font.variations().find_by_tag(tag_from_bytes(WEIGHT_AXIS));
    let actual_weight = match axis {
        Some(axis) => (request.weight as f32).clamp(axis.min_value(), axis.max_value()),
        None => attributes.weight().0 as f32,
    };
    if actual_italic == request.italic && actual_weight == request.weight as f32 {
        return None;
    }
    Some(format!(
        "closest available face has slant {:?}, weight {}{}",
        attributes.style(),
        actual_weight,
        if axis.is_some() {
            " (variable range)"
        } else {
            " (static face)"
        }
    ))
}
