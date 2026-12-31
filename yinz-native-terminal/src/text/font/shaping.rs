use crate::text::font::is_joining_control;
use crate::text::font::script_of;
use crate::text::font::FontFeature;
use crate::text::font::FontId;
use crate::text::font::FontStack;
use crate::text::font::ShapedGlyph;
use crate::text::font::Shaping;
use crate::text::font::LIGATURE_FEATURES;
use crate::text::font::MAX_SHAPED_RUNS;
use crate::text::font::MIN_SHAPED_RUNS;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use swash::shape::cluster::Glyph;
use swash::shape::{Direction, ShapeContext};
use swash::tag_from_bytes;
use swash::text::cluster::{CharCluster, Parser, Token};
use swash::text::Script;

pub(super) fn effective_features(requested: &[FontFeature], ligatures: bool) -> Vec<FontFeature> {
    if requested.is_empty() {
        return Vec::new();
    }
    let mut features = Vec::new();
    if !ligatures {
        for tag in LIGATURE_FEATURES {
            if !requested.iter().any(|feature| &feature.tag == tag) {
                features.push(FontFeature {
                    tag: *tag,
                    value: 0,
                });
            }
        }
    }
    features.extend_from_slice(requested);
    features
}

// Swash 0.2 can loop on Myanmar and SignWriting or panic reordering two Khmer
// vowels with pre-base glyphs. Even a caught panic would print to the terminal.
pub(super) fn needs_harfrust(script: Script, text: &str) -> bool {
    let prebase = |ch| matches!(ch, '\u{17be}'..='\u{17c5}');
    matches!(script, Script::Myanmar | Script::SignWriting)
        || (script == Script::Khmer
            && text
                .chars()
                .zip(text.chars().skip(1))
                .any(|(a, b)| prebase(a) && prebase(b)))
}

impl FontStack {
    pub(crate) fn update_shaping(&mut self, options: &super::FontOptions) {
        // Derive from the original requests, never from already-expanded features.
        self.features = effective_features(&options.features, options.ligatures);
        self.shapes = options.ligatures || !self.features.is_empty();
        self.shaped
            .retain(|(_, shaping), _| *shaping == Shaping::Cluster);
        self.forget_shaped_labels();
        self.report_unprovided_features(&options.features);
    }

    /// Sizes the shaped-entry cache for a grid of `cells` cells, clamped to
    /// `MIN_SHAPED_RUNS..=MAX_SHAPED_RUNS` (4096 to 32768 entries).
    ///
    /// A run spans at least two cells, so one screen holds at most `cells / 2`
    /// distinct runs, and a scroll-animation strip at most another `cells / 2`.
    /// Clusters share the total but are shaped only on atlas misses. Below the
    /// ceiling, a full rebuild therefore finds every run it shaped on the
    /// previous rebuild instead of clearing the cache partway through each
    /// pass. Shrinking the capacity below the current total clears the cache on
    /// the next miss, a one-time reshape of one screen.
    pub(crate) fn fit_shaped_runs(&mut self, cells: usize) {
        self.shaped_capacity = cells.clamp(MIN_SHAPED_RUNS, MAX_SHAPED_RUNS);
    }

    pub fn shape(&mut self, font: FontId, text: &str) -> Rc<[ShapedGlyph]> {
        self.shape_as(font, text, Shaping::Run)
    }

    pub fn shape_cluster(&mut self, font: FontId, text: &str) -> Rc<[ShapedGlyph]> {
        self.shape_as(font, text, Shaping::Cluster)
    }

    pub(super) fn shape_as(
        &mut self,
        font: FontId,
        text: &str,
        shaping: Shaping,
    ) -> Rc<[ShapedGlyph]> {
        if let Some(cached) = self
            .shaped
            .get(&(font, shaping))
            .and_then(|runs| runs.get(text))
        {
            return Rc::clone(cached);
        }
        let shaped: Rc<[ShapedGlyph]> = match shaping {
            Shaping::Run => self.shape_uncached(font, text),
            Shaping::Cluster => self.shape_cluster_uncached(font, text),
        }
        .into();
        if self.shaped.values().map(HashMap::len).sum::<usize>() >= self.shaped_capacity {
            self.shaped.clear();
        }
        self.shaped
            .entry((font, shaping))
            .or_default()
            .insert(text.to_owned(), Rc::clone(&shaped));
        shaped
    }

    pub(super) fn shape_cluster_uncached(&mut self, font: FontId, text: &str) -> Vec<ShapedGlyph> {
        let mut glyphs = Vec::new();
        let mut pen = 0.0f32;
        self.shape_text(font, self.size, text, script_of(text), &[], |_, cluster| {
            for glyph in cluster {
                glyphs.push(ShapedGlyph {
                    cell: 0,
                    span: 1,
                    glyph: glyph.id,
                    dx: (pen + glyph.x).round() as i32,
                    dy: glyph.y.round() as i32,
                    advance: glyph.advance.round() as i32,
                });
                pen += glyph.advance;
            }
        });
        glyphs
    }

    pub(super) fn shape_text(
        &mut self,
        font: FontId,
        size: f32,
        text: &str,
        script: Script,
        features: &[FontFeature],
        mut emit: impl FnMut(usize, &[Glyph]),
    ) {
        let Some(face) = self.faces.get(font.0).copied() else {
            return;
        };
        if needs_harfrust(script, text) {
            return self.shape_with_harfrust(font, size, text, features, emit);
        }
        let mut clusters = Vec::new();
        // Other malformed clusters must not take the window down.
        let finished = catch_unwind(AssertUnwindSafe(|| {
            let mut shaper = self
                .shaping
                .builder(face)
                .script(script)
                .direction(Direction::LeftToRight)
                .size(size)
                .features(features.iter().map(|f| (tag_from_bytes(&f.tag), f.value)))
                .normalized_coords(self.coords[font.0].iter())
                .build();
            shaper.add_str(text);
            shaper.shape_with(|cluster| {
                clusters.push((cluster.source.start as usize, cluster.glyphs.to_vec()));
            });
        }));
        if finished.is_err() {
            self.shaping = ShapeContext::new();
            return self.shape_with_harfrust(font, size, text, features, emit);
        }
        for (start, glyphs) in &clusters {
            emit(*start, glyphs);
        }
    }

    fn shape_with_harfrust(
        &self,
        font: FontId,
        size: f32,
        text: &str,
        features: &[FontFeature],
        mut emit: impl FnMut(usize, &[Glyph]),
    ) {
        use harfrust::{
            BufferFlags, Feature, NormalizedCoord, ShapeOptions, ShaperData, ShaperInstance, Tag,
        };

        let index = self
            .loaded
            .iter()
            .find_map(|((_, index, _), id)| (*id == font).then_some(*index))
            .unwrap_or(0);
        let Ok(face) = harfrust::FontRef::from_index(self.faces[font.0].data, index) else {
            return;
        };
        let data = ShaperData::new(&face);
        let coords = self.coords[font.0]
            .iter()
            .copied()
            .map(NormalizedCoord::from_bits);
        let instance = ShaperInstance::from_coords(&face, coords);
        let shaper = data.shaper(&face).instance(Some(&instance)).build();
        let scale = size / shaper.units_per_em().max(1) as f32;
        let features: Vec<_> = features
            .iter()
            .map(|f| Feature::new(Tag::new(&f.tag), f.value.into(), ..))
            .collect();
        let mut buffer = harfrust::UnicodeBuffer::new();
        buffer.push_str(text);
        buffer.guess_segment_properties();
        buffer.set_direction(harfrust::Direction::LeftToRight);
        // A vowel sign with a cell of its own starts a cluster without a consonant. Swash adds no
        // placeholder for the missing one, and its width would push the marks out of the cell.
        buffer.set_flags(BufferFlags::DO_NOT_INSERT_DOTTED_CIRCLE);
        let shaped = shaper.shape(buffer, ShapeOptions::new().features(&features));
        let mut positions = shaped.glyph_positions().iter();
        let mut glyphs = Vec::new();
        for cluster in shaped.glyph_infos().chunk_by(|a, b| a.cluster == b.cluster) {
            glyphs.clear();
            for (info, pos) in cluster.iter().zip(&mut positions) {
                glyphs.push(Glyph {
                    id: info.glyph_id as u16,
                    x: pos.x_offset as f32 * scale,
                    y: pos.y_offset as f32 * scale,
                    advance: pos.x_advance as f32 * scale,
                    ..Glyph::default()
                });
            }
            emit(cluster[0].cluster as usize, &glyphs);
        }
    }

    pub(super) fn shaping_text<'a>(
        &self,
        font: FontId,
        text: &'a str,
    ) -> std::borrow::Cow<'a, str> {
        let unmapped_control =
            |character: char| is_joining_control(character) && self.map(font, character).is_none();
        if text.chars().any(unmapped_control) {
            std::borrow::Cow::Owned(
                text.chars()
                    .filter(|character| !unmapped_control(*character))
                    .collect(),
            )
        } else {
            std::borrow::Cow::Borrowed(text)
        }
    }

    pub(super) fn shape_uncached(&mut self, font: FontId, text: &str) -> Vec<ShapedGlyph> {
        let Some(face) = self.faces.get(font.0).copied() else {
            return Vec::new();
        };
        let charmap = face.charmap();
        let coords = &self.coords[font.0];
        let mut shaper = self
            .shaping
            .builder(face)
            .script(Script::Latin)
            .direction(Direction::LeftToRight)
            .size(self.size)
            .features(
                self.features
                    .iter()
                    .map(|feature| (tag_from_bytes(&feature.tag), feature.value)),
            )
            .normalized_coords(coords.iter())
            .build();
        let natural = self.placement.natural_width as f32;
        let stretch = self.metrics.width as i32 - self.placement.natural_width as i32;

        let mut cluster = CharCluster::new();
        let mut parser = Parser::new(
            Script::Latin,
            text.chars().enumerate().map(|(index, character)| Token {
                ch: character,
                offset: index as u32,
                len: 1,
                info: character.into(),
                data: 0,
            }),
        );
        while parser.next(&mut cluster) {
            cluster.map(|character| charmap.map(character));
            shaper.add_cluster(&cluster);
        }

        let mut glyphs = Vec::new();
        shaper.shape_with(|shaped| {
            let cell = shaped.source.start as usize;
            let span = (shaped.source.end as usize).saturating_sub(cell).max(1);
            let mut pen = 0.0f32;
            for glyph in shaped.glyphs {
                let cells_in = if stretch != 0 && natural > 0.0 {
                    (pen / natural).round() as i32
                } else {
                    0
                };
                glyphs.push(ShapedGlyph {
                    cell,
                    span,
                    glyph: glyph.id,
                    dx: (pen + glyph.x).round() as i32 + cells_in * stretch,
                    dy: glyph.y.round() as i32,
                    advance: glyph.advance.round() as i32,
                });
                pen += glyph.advance;
            }
        });
        glyphs
    }
}
