//! The fonts of button labels and pane titles, which need not be monospace: their faces, how they sit
//! in the terminal's cells, and their shaped text. Without such a font, a label is drawn in cells like
//! any other text.
use crate::text::font::{
    farthest, own_script, wants_color, FaceRequest, FaceStyle, FontFeature, FontId, FontOptions,
    FontStack, Glyph, GlyphBitmap, GlyphId, EMBEDDED_BOLD_THRESHOLD, LIGATURE_FEATURES,
    MAX_FONT_SIZE, MIN_FONT_SIZE, PRIMARY_SOURCES, TEXT_PRESENTATION,
};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use swash::shape::Direction;
use swash::tag_from_bytes;
use swash::text::{Category, Codepoint, Script};
use swash::zeno::Vector;

/// Shaped labels kept before the next miss clears them all. A screen shows far fewer.
const MAX_SHAPED_LABELS: usize = 2048;

/// The steps per pixel at which label glyphs are sized and placed.
pub const LABEL_STEPS: u32 = 4;

/// The font of one kind of label. A part that is `None` follows the label's own style, or for the
/// family the terminal's.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct LabelFont {
    pub family: Option<String>,
    pub weight: Option<u16>,
    pub italic: Option<bool>,
    /// In pixels, or `None` for the terminal's size. It is bounded on its own, so a terminal size
    /// that is out of range does not change it.
    pub size: Option<f32>,
}

impl LabelFont {
    pub fn scaled(&self, scale: f32) -> Self {
        Self {
            size: self.size.map(|size| size * scale),
            ..self.clone()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LabelKind {
    Button,
    Title,
}

impl LabelKind {
    const ALL: [Self; 2] = [Self::Button, Self::Title];
}

/// The font of one kind of label as loaded, and its place in a cell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct LabelFaces {
    faces: [FontId; 4],
    /// Whether they are the terminal's font, whose ligatures and features then apply.
    terminal: bool,
    /// The size asked for, before it is cut to what fits a cell.
    requested: f32,
    size: f32,
    /// The pixels from the terminal's baseline up to the label's, which centres capitals alike.
    rise: i32,
}

/// The face, size and place of the labels of one kind and style.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LabelFace {
    pub font: FontId,
    pub size: f32,
    pub rise: i32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LabelGlyph {
    pub glyph: GlyphId,
    /// The index of its first character in the shaped text.
    pub source: usize,
    /// Pixels from the start of the text and up from its baseline.
    pub x: f32,
    pub y: f32,
    /// Where the text up to and including this glyph's characters ends.
    pub end: f32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ShapedLabel {
    pub glyphs: Vec<LabelGlyph>,
    pub width: f32,
}

#[derive(Default)]
pub(super) struct Labels {
    fonts: [Option<LabelFaces>; 2],
    /// By font and the bits of its size.
    shaped: HashMap<(FontId, u32), HashMap<String, Rc<ShapedLabel>>>,
}

impl FontStack {
    /// Loads the label fonts of `options`. The terminal's own faces and metrics are final by now.
    pub(super) fn load_labels(&mut self, options: &FontOptions) {
        for kind in LabelKind::ALL {
            let label = match kind {
                LabelKind::Button => &options.buttons,
                LabelKind::Title => &options.titles,
            };
            let Some(label) = label else {
                continue;
            };
            let named = label
                .family
                .as_deref()
                .and_then(|family| self.named_faces(kind, family, label, options));
            let terminal = named.is_none() || self.is_terminal_family(label, options);
            let faces = named.unwrap_or_else(|| self.terminal_faces(kind, label, options));
            let requested = label
                .size
                .unwrap_or(options.size)
                .clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
            self.labels.fonts[kind as usize] = Some(LabelFaces {
                faces,
                terminal,
                requested,
                size: requested,
                rise: 0,
            });
        }
        self.place_labels();
    }

    fn label_request(&self, label: &LabelFont, style: FaceStyle) -> FaceRequest {
        let own = self.request(style);
        FaceRequest {
            weight: label.weight.unwrap_or(own.weight),
            italic: label.italic.unwrap_or(own.italic),
        }
    }

    /// Whether the family set for labels is the terminal's, perhaps by another of its names: both
    /// have the same face for every style.
    fn is_terminal_family(&self, label: &LabelFont, options: &FontOptions) -> bool {
        let terminal = options.family.as_deref().filter(|_| self.named_primary);
        let Some(((family, terminal), discovery)) =
            label.family.as_deref().zip(terminal).zip(self.discovery)
        else {
            return false;
        };
        FaceStyle::ALL.into_iter().all(|style| {
            let request = self.label_request(label, style);
            discovery.match_family(family, request) == discovery.match_family(terminal, request)
        })
    }

    /// The faces of a family set for labels, or `None` if it cannot be used.
    fn named_faces(
        &mut self,
        kind: LabelKind,
        family: &str,
        label: &LabelFont,
        options: &FontOptions,
    ) -> Option<[FontId; 4]> {
        if self.discovery.is_none() {
            report!(
                "{:?} font family {:?} is not looked up: {}; using the terminal's font",
                kind,
                family,
                if options.system_fonts {
                    "system font discovery unavailable"
                } else {
                    "system_fonts is off"
                }
            );
            return None;
        }
        let mut found = self.requested_faces(family, label);
        if found
            .iter()
            .flatten()
            .any(|font| self.lacks_outlines(*font))
        {
            report!(
                "the font family {:?} has no outlines for {:?} labels; using the terminal's font",
                family,
                kind
            );
            return None;
        }
        let regular = found.iter().flatten().next().copied();
        if regular.is_none() {
            report!(
                "no font family named {:?} resolved for {:?} labels; using the terminal's font",
                family,
                kind
            );
        }
        let regular = regular?;
        Some(FaceStyle::ALL.map(|style| found[style.index()].take().unwrap_or(regular)))
    }

    /// Whether a font has letters or digits but no outlines for them, as one of bitmaps. Labels are
    /// drawn only from outlines.
    fn lacks_outlines(&mut self, font: FontId) -> bool {
        let mut ascii = ('0'..='9').chain('A'..='Z').chain('a'..='z');
        ascii.any(|letter| self.map(font, letter).is_some())
            && self.reach_of(&[font], self.size).is_none()
    }

    /// The faces of `family` for each style of a label. Styles that ask for the same face look it up,
    /// and report a mismatch, once.
    fn requested_faces(&mut self, family: &str, label: &LabelFont) -> [Option<FontId>; 4] {
        let mut known: Vec<(FaceRequest, Option<FontId>)> = Vec::new();
        FaceStyle::ALL.map(|style| {
            let request = self.label_request(label, style);
            if let Some((_, font)) = known.iter().find(|(asked, _)| *asked == request) {
                return *font;
            }
            let font = self.requested_face(family, style, request);
            known.push((request, font));
            font
        })
    }

    /// The terminal's own faces in the style of a label, without those that have only bitmaps.
    fn terminal_faces(
        &mut self,
        kind: LabelKind,
        label: &LabelFont,
        options: &FontOptions,
    ) -> [FontId; 4] {
        // Another weight comes from the family, if the terminal uses one.
        let family = options.family.as_deref().filter(|_| self.named_primary);
        let found = match family.filter(|_| label.weight.is_some()) {
            Some(family) => self.requested_faces(family, label),
            None => [None; 4],
        };
        FaceStyle::ALL.map(|style| {
            let request = self.label_request(label, style);
            let own = |bold| FaceStyle::of(bold, request.italic);
            // The embedded faces come first in the stack.
            let embedded = FontId(own(request.weight > EMBEDDED_BOLD_THRESHOLD).index());
            let faces: Vec<FontId> = if label.weight.is_none() {
                self.faces_for(own(style.is_bold())).collect()
            } else {
                // `primary` has the bold ones for a heavy terminal font, which need not be the
                // label's.
                let own = match self.named_primary {
                    true => self.primary[embedded.0],
                    false => embedded,
                };
                vec![found[style.index()].unwrap_or(own)]
            };
            let usable = faces.iter().find(|font| !self.lacks_outlines(**font));
            let face = usable.copied().unwrap_or(embedded);
            if faces.first() != Some(&face) {
                report!(
                    "the terminal's {:?} font has no outlines for {:?} labels; using another face",
                    style,
                    kind
                );
            }
            face
        })
    }

    /// Fits the label fonts into the current cell. Returns whether any changed.
    pub(super) fn place_labels(&mut self) -> bool {
        let before = self.labels.fonts;
        for kind in LabelKind::ALL {
            let Some(label) = before[kind as usize] else {
                continue;
            };
            let (baseline, height) = (self.metrics.baseline as f32, self.metrics.height as f32);
            let (above, below) = self
                .reach_of(&label.faces, label.requested)
                .unwrap_or((0.0, 0.0));
            // Whole rows above and below the baseline: one less than the cell has leaves room to
            // round both up.
            let size = if above.ceil() + below.ceil() <= height {
                label.requested
            } else {
                let fit = (height - 1.0) / (above + below);
                (label.requested * fit.min(1.0)).max(MIN_FONT_SIZE)
            };
            let fit = size / label.requested;
            let (above, below) = ((above * fit).ceil(), (below * fit).ceil());
            let capital = |stack: &mut Self, font: FontId, size| {
                stack
                    .reach(font.0, size, std::iter::once('H'))
                    .map(|(above, _)| above)
            };
            let own = capital(self, label.faces[0], size);
            let terminal = capital(self, self.primary[0], self.size);
            let centred = own
                .zip(terminal)
                .map_or(0.0, |(own, terminal)| ((terminal - own) / 2.0).round());
            // Letters stay inside the cell even if capitals are then off centre.
            let rise = centred.max(baseline + below - height).min(baseline - above);
            self.labels.fonts[kind as usize] = Some(LabelFaces {
                size,
                rise: rise as i32,
                ..label
            });
        }
        self.labels.fonts != before
    }

    /// How far any of the label fonts' letters reach above and below the terminal's baseline.
    pub(super) fn label_reach(&mut self) -> Option<(f32, f32)> {
        let fonts = self.labels.fonts;
        fonts
            .into_iter()
            .flatten()
            .filter_map(|label| {
                let (above, below) = self.reach_of(&label.faces, label.size)?;
                let rise = label.rise as f32;
                Some((above + rise, below - rise))
            })
            .reduce(farthest)
    }

    /// The font of labels in `style`, or `None` if they are drawn in cells.
    pub fn label_face(&self, kind: LabelKind, style: FaceStyle) -> Option<LabelFace> {
        self.labels.fonts[kind as usize].map(|label| LabelFace {
            font: label.faces[style.index()],
            size: label.size,
            rise: label.rise,
        })
    }

    /// Whether labels have `text` in `font`. An emoji that other text has in color is not, even if
    /// the font has it in one color.
    pub fn draws(&self, font: FontId, text: &str) -> bool {
        let in_color = wants_color(text) && !text.contains(TEXT_PRESENTATION);
        !in_color
            && text
                .chars()
                .all(|character| self.map(font, character).is_some())
    }

    /// The features set for labels in `font`: those of other text if it is the terminal's font.
    /// Another font keeps its own ligatures.
    fn label_features(&self, font: FontId) -> Vec<FontFeature> {
        let mut labels = self.labels.fonts.iter().flatten();
        if !labels.any(|label| label.terminal && label.faces.contains(&font)) {
            return Vec::new();
        }
        if self.shapes {
            return self.features.clone();
        }
        let off = |tag: &[u8; 4]| FontFeature {
            tag: *tag,
            value: 0,
        };
        LIGATURE_FEATURES.map(off).to_vec()
    }

    /// Forgets text shaped with other features.
    pub(super) fn forget_shaped_labels(&mut self) {
        self.labels.shaped.clear();
    }

    /// Shapes `text` with the font's own advances and kerning.
    pub fn shape_label(&mut self, font: FontId, size: f32, text: &str) -> Rc<ShapedLabel> {
        let key = (font, size.to_bits());
        if let Some(shaped) = self
            .labels
            .shaped
            .get(&key)
            .and_then(|texts| texts.get(text))
        {
            return Rc::clone(shaped);
        }
        let shaped = Rc::new(self.shape_label_uncached(font, size, text));
        let kept = self.labels.shaped.values().map(HashMap::len).sum::<usize>();
        if kept >= MAX_SHAPED_LABELS {
            self.labels.shaped.clear();
        }
        self.labels
            .shaped
            .entry(key)
            .or_default()
            .insert(text.to_owned(), Rc::clone(&shaped));
        shaped
    }

    fn shape_label_uncached(&mut self, font: FontId, size: f32, text: &str) -> ShapedLabel {
        let Some(face) = self.faces.get(font.0).copied() else {
            return ShapedLabel::default();
        };
        let features = self.label_features(font);
        // The shaper reports bytes.
        let characters: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
        let mut label = ShapedLabel::default();
        for (run, script) in script_runs(text) {
            let mut shaper = self
                .shaping
                .builder(face)
                .script(script)
                .direction(Direction::LeftToRight)
                .size(size)
                .features(
                    features
                        .iter()
                        .map(|feature| (tag_from_bytes(&feature.tag), feature.value)),
                )
                .normalized_coords(self.coords[font.0].iter())
                .build();
            shaper.add_str(&text[run.clone()]);
            shaper.shape_with(|cluster| {
                let start = run.start + cluster.source.start as usize;
                let source = characters.partition_point(|at| *at < start);
                let end = label.width + cluster.advance();
                let mut pen = label.width;
                for glyph in cluster.glyphs {
                    label.glyphs.push(LabelGlyph {
                        glyph: glyph.id,
                        source,
                        x: pen + glyph.x,
                        y: glyph.y,
                        end,
                    });
                    pen += glyph.advance;
                }
                label.width = end;
            });
        }
        label
    }

    /// A label glyph at `size` and `shift`, in steps of a pixel's [`LABEL_STEPS`]th. The shift moves
    /// it right.
    pub fn rasterize_label(&mut self, glyph: Glyph, size: u32, shift: u32) -> Option<GlyphBitmap> {
        let font = *self.faces.get(glyph.font.0)?;
        let coords = self.coords[glyph.font.0].clone();
        let pixels = |steps: u32| steps as f32 / LABEL_STEPS as f32;
        self.render_shifted(
            font,
            &coords,
            glyph.glyph,
            pixels(size),
            PRIMARY_SOURCES,
            Vector::new(pixels(shift), 0.0),
        )
    }
}

/// The bytes of `text` that are in one script each, whose rules differ. Characters in no script of
/// their own, such as spaces, go with those before them, or after them at the start.
fn script_runs(text: &str) -> Vec<(Range<usize>, Script)> {
    let is_mark = |character: char| {
        matches!(
            character.category(),
            Category::Mark
                | Category::NonspacingMark
                | Category::SpacingMark
                | Category::EnclosingMark
        )
    };
    let mut runs: Vec<(Range<usize>, Option<Script>)> = Vec::new();
    let mut characters = text.char_indices().peekable();
    while let Some((start, base)) = characters.next() {
        let mut script = own_script(base);
        let mut end = start + base.len_utf8();
        // A mark is shaped with its base, which has the mark's script if it has none.
        while let Some((at, mark)) = characters.next_if(|(_, next)| is_mark(*next)) {
            script = script.or_else(|| own_script(mark));
            end = at + mark.len_utf8();
        }
        match runs.last_mut() {
            Some((run, last)) if script.is_none() || last.is_none() || *last == script => {
                run.end = end;
                *last = last.or(script);
            },
            _ => runs.push((start..end, script)),
        }
    }
    runs.into_iter()
        .map(|(run, script)| (run, script.unwrap_or(Script::Common)))
        .collect()
}

#[cfg(test)]
#[path = "unit/labels.rs"]
pub(crate) mod tests;
