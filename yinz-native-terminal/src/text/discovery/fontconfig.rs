//! Font discovery through fontconfig, which also ranks the fonts.

use std::ffi::{c_int, CString};
use std::path::PathBuf;

use crate::text::font::FaceRequest;

// The `fontconfig` crate only reaches the process-wide configuration. Reload needs one that it
// can replace, and fallback needs to match against the fonts that cover a character.
#[expect(
    unsafe_code,
    reason = "no crate wraps an owned fontconfig configuration or matching in a font set"
)]
mod ffi;

fn library_name() -> Option<&'static str> {
    cfg!(target_os = "linux").then_some("libfontconfig.so.1")
}

const FC_WEIGHTS: [(u16, c_int); 11] = [
    (100, 0),
    (200, 40),
    (300, 50),
    (350, 55),
    (380, 75),
    (400, 80),
    (500, 100),
    (600, 180),
    (700, 200),
    (800, 205),
    (900, 210),
];
const FC_SLANT_ROMAN: c_int = 0;
const FC_SLANT_ITALIC: c_int = 100;
const FC_MONO: c_int = 100;

const MAX_FAMILY_NAMES: c_int = 8;

pub(super) fn fontconfig_weight(weight: u16) -> c_int {
    let weight = weight.clamp(FC_WEIGHTS[0].0, FC_WEIGHTS[FC_WEIGHTS.len() - 1].0);
    for pair in FC_WEIGHTS.windows(2) {
        let ((low, low_fc), (high, high_fc)) = (pair[0], pair[1]);
        if weight <= high {
            let span = (high - low) as f32;
            let along = (weight - low) as f32 / span;
            return (low_fc as f32 + along * (high_fc - low_fc) as f32).round() as c_int;
        }
    }
    FC_WEIGHTS[FC_WEIGHTS.len() - 1].1
}

pub(super) struct Fontconfig(ffi::Config);

impl Fontconfig {
    pub(super) fn load() -> Option<Self> {
        let Some(library) = library_name() else {
            report!(
                "system font discovery has no backend on this platform; \
                 falling back to the embedded fonts"
            );
            return None;
        };
        Self::load_from(library)
    }

    pub(super) fn load_from(library: &str) -> Option<Self> {
        let api = match ffi::Api::open(library) {
            Ok(api) => api,
            Err(e) => {
                report!(
                    "system font discovery is unavailable ({}); \
                     falling back to the embedded fonts",
                    e
                );
                return None;
            },
        };
        let Some(config) = api.load_config() else {
            report!("fontconfig produced no configuration");
            return None;
        };
        // Fontconfig can return a valid config even when no directory was readable.
        config.has_fonts().then_some(Self(config))
    }

    #[cfg(test)]
    pub(super) fn synthetic(directory: &std::path::Path) -> Option<Self> {
        let config = ffi::Api::open(library_name()?)
            .ok()?
            .directory_config(directory)?;
        config.has_fonts().then_some(Self(config))
    }

    pub(super) fn match_codepoint(
        &self,
        request: FaceRequest,
        character: char,
    ) -> Option<(PathBuf, u32)> {
        // Only score fonts that might cover the character. Fontconfig still ranks them.
        let mut candidates = self.0.fonts_for(character)?;
        let charset = self.0.charset(character)?;
        let mut pattern = self.0.pattern()?;
        pattern.add_string(c"family", c"monospace");
        add_face(&mut pattern, request);
        pattern.add_charset(c"charset", &charset);
        pattern.substitute();
        describe(&candidates.best_match(&mut pattern)?, character)
    }

    pub(super) fn match_emoji(&self, character: char) -> Option<(PathBuf, u32)> {
        let charset = self.0.charset(character)?;
        let mut pattern = self.0.pattern()?;
        pattern.add_string(c"family", c"emoji");
        pattern.add_bool(c"color", true);
        pattern.add_charset(c"charset", &charset);
        pattern.substitute();
        describe(&self.0.best_match(&mut pattern)?, character)
    }

    pub(super) fn match_family(
        &self,
        family: &str,
        request: FaceRequest,
    ) -> Option<(PathBuf, u32)> {
        let requested = CString::new(family).ok()?;
        let mut pattern = self.0.pattern()?;
        pattern.add_string(c"family", &requested);
        add_face(&mut pattern, request);
        pattern.substitute();
        let matched = self.0.best_match(&mut pattern)?;
        if !answers_to(&matched, family) {
            return None;
        }
        locate(&matched)
    }

    pub(super) fn monospace_families(&self) -> Vec<String> {
        let Some(mut pattern) = self.0.pattern() else {
            return Vec::new();
        };
        pattern.add_integer(c"spacing", FC_MONO);
        let mut families = self.0.list(&mut pattern, c"family");
        super::scan::sort_families(&mut families);
        families
    }
}

fn add_face(pattern: &mut ffi::Pattern<'_>, request: FaceRequest) {
    pattern.add_integer(c"weight", fontconfig_weight(request.weight));
    let slant = if request.italic {
        FC_SLANT_ITALIC
    } else {
        FC_SLANT_ROMAN
    };
    pattern.add_integer(c"slant", slant);
}

fn answers_to(matched: &ffi::Pattern<'_>, requested: &str) -> bool {
    (0..MAX_FAMILY_NAMES)
        .map_while(|index| matched.string(c"family", index))
        .any(|name| {
            name.to_str()
                .is_ok_and(|name| name.eq_ignore_ascii_case(requested))
        })
}

fn describe(matched: &ffi::Pattern<'_>, character: char) -> Option<(PathBuf, u32)> {
    if !matched.may_cover(character) {
        return None;
    }
    locate(matched)
}

fn locate(matched: &ffi::Pattern<'_>) -> Option<(PathBuf, u32)> {
    let path = matched.string(c"file", 0)?.to_str().ok()?;
    let index = matched.integer(c"index").unwrap_or(0);
    Some((PathBuf::from(path), face_index(index)))
}

/// fontconfig packs a variable font's named instance into the upper 16
/// bits of FC_INDEX (`instance << 16 | face`). Only the lower 16 bits
/// address a face in the file; the weight is applied separately through
/// the variation axes, so the instance number is dropped here.
pub(super) fn face_index(index: c_int) -> u32 {
    (index as u32) & 0xffff
}
