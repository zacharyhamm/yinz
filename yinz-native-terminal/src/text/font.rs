use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use anyhow::{anyhow, Result};
use swash::scale::{ScaleContext, Source, StrikeWith};
use swash::shape::ShapeContext;
use swash::text::{Codepoint, Script};
use swash::FontRef;

use crate::text::discovery::Discovery;

#[cfg(test)]
pub(crate) use labels::tests as labels_tests;
pub use labels::{LabelFace, LabelFont, LabelGlyph, LabelKind, ShapedLabel, LABEL_STEPS};
pub use swash::GlyphId;

mod clusters;
mod files;
mod labels;
mod lookup;
mod raster;
mod shaping;

use files::{face, font_file, has_weight_axis, is_color_capable, weight_coords, STATIC_FACE};
use lookup::is_private_use;
use raster::{as_drawn, crop_to_cell, Fit};
use shaping::effective_features;

pub const DEFAULT_FONT_SIZE: f32 = 16.0;
const PIXELS_PER_INCH: f32 = if cfg!(target_os = "macos") {
    72.0
} else {
    96.0
};
const POINTS_PER_INCH: f32 = 72.0;
pub const DEFAULT_LIGATURES: bool = true;
pub const DEFAULT_FONT_WEIGHT: u16 = 400;
const BOLD_WEIGHT_STEP: u16 = 300;
const MAX_FONT_WEIGHT: u16 = 900;
const EMBEDDED_BOLD_THRESHOLD: u16 = 500;
const WEIGHT_AXIS: &[u8; 4] = b"wght";
const LIGATURE_FEATURES: [&[u8; 4]; 3] = [b"liga", b"calt", b"dlig"];

pub const MIN_FONT_SIZE: f32 = 4.0;
pub const MAX_FONT_SIZE: f32 = 512.0;
/// The shaped-entry floor: the capacity of a stack not yet fitted to a grid,
/// and of any grid of this many cells or fewer.
const MIN_SHAPED_RUNS: usize = 4096;
/// The hard ceiling on shaped entries a stack holds, whatever its grid
/// (about 5-10 MB of short runs).
const MAX_SHAPED_RUNS: usize = 32768;
const MAX_CLUSTER_FONTS: usize = 4096;
const FALLBACK_OVERHANG: f32 = 1.25;
const CLUSTER_ADVANCE_TOLERANCE: f32 = 1.6;

const PRIMARY_SOURCES: &[Source] = &[Source::Outline];
const FALLBACK_SOURCES: &[Source] = &[
    Source::ColorOutline(0),
    Source::ColorBitmap(StrikeWith::BestFit),
    Source::Outline,
];

const REGULAR: &[u8] = include_bytes!("../../assets/fonts/IosevkaTerm-Regular.ttf");
const BOLD: &[u8] = include_bytes!("../../assets/fonts/IosevkaTerm-Bold.ttf");
const ITALIC: &[u8] = include_bytes!("../../assets/fonts/IosevkaTerm-Italic.ttf");
const BOLD_ITALIC: &[u8] = include_bytes!("../../assets/fonts/IosevkaTerm-BoldItalic.ttf");
const CJK: &[u8] = include_bytes!("../../assets/fonts/NotoSansMonoCJK-Regular.otf");
#[cfg(bundled_emoji)]
const EMOJI: Option<&[u8]> = Some(include_bytes!("../../assets/fonts/NotoColorEmoji.ttf"));
#[cfg(not(bundled_emoji))]
const EMOJI: Option<&[u8]> = None;
const SYMBOLS: &[u8] = include_bytes!("../../assets/fonts/SymbolsNerdFontMono-Regular.ttf");
const SYMBOLS_FONT: FontId = FontId(6);
const EMOJI_FONT: FontId = FontId(5);
const EMOJI_PROBE: char = '\u{1f600}';
const TEXT_PRESENTATION: char = '\u{fe0e}';

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FaceStyle {
    Regular,
    Bold,
    Italic,
    BoldItalic,
}

impl FaceStyle {
    /// Every style, by its [`Self::index`].
    pub const ALL: [Self; 4] = [Self::Regular, Self::Bold, Self::Italic, Self::BoldItalic];

    pub fn of(bold: bool, italic: bool) -> Self {
        match (bold, italic) {
            (false, false) => FaceStyle::Regular,
            (true, false) => FaceStyle::Bold,
            (false, true) => FaceStyle::Italic,
            (true, true) => FaceStyle::BoldItalic,
        }
    }

    pub fn index(self) -> usize {
        match self {
            FaceStyle::Regular => 0,
            FaceStyle::Bold => 1,
            FaceStyle::Italic => 2,
            FaceStyle::BoldItalic => 3,
        }
    }

    pub fn is_bold(self) -> bool {
        matches!(self, FaceStyle::Bold | FaceStyle::BoldItalic)
    }

    pub fn is_italic(self) -> bool {
        matches!(self, FaceStyle::Italic | FaceStyle::BoldItalic)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellMetrics {
    pub width: u32,
    pub height: u32,
    pub baseline: u32,
    pub underline_top: u32,
    pub strikeout_top: u32,
    pub stroke: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FontId(usize);

/// A face from a family set for one style. One that measures the same cell
/// as the regular face is drawn as-is, like a primary face; any other is
/// fitted into the cell like a fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StyleFace {
    font: FontId,
    in_cell: bool,
}

impl FontId {
    pub const SPRITES: FontId = FontId(usize::MAX);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Glyph {
    pub font: FontId,
    pub glyph: GlyphId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GlyphContent {
    Mask,
    Color,
}

impl GlyphContent {
    pub fn channels(self) -> u32 {
        match self {
            GlyphContent::Mask => 1,
            GlyphContent::Color => 4,
        }
    }
}

#[derive(Clone)]
pub struct GlyphBitmap {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub coverage: Vec<u8>,
    pub content: GlyphContent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FaceRequest {
    pub weight: u16,
    pub italic: bool,
}

impl FaceRequest {
    pub fn weighted(style: FaceStyle, regular: u16) -> Self {
        Self {
            weight: if style.is_bold() {
                bold_weight(regular)
            } else {
                regular
            },
            italic: style.is_italic(),
        }
    }
}

impl From<FaceStyle> for FaceRequest {
    fn from(style: FaceStyle) -> Self {
        Self::weighted(style, DEFAULT_FONT_WEIGHT)
    }
}

fn embedded_faces_for(weight: u16) -> [FontId; 4] {
    if weight > EMBEDDED_BOLD_THRESHOLD {
        [FontId(1), FontId(1), FontId(3), FontId(3)]
    } else {
        [FontId(0), FontId(1), FontId(2), FontId(3)]
    }
}

pub fn bold_weight(regular: u16) -> u16 {
    regular
        .saturating_add(BOLD_WEIGHT_STEP)
        .min(MAX_FONT_WEIGHT)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FontFeature {
    pub tag: [u8; 4],
    pub value: u16,
}

impl FontFeature {
    /// Shares the configuration validator so config, server and shaping agree.
    pub fn parse(text: &str) -> Option<Self> {
        yinz_types::input::native_terminal::parse_font_feature(text)
            .map(|(tag, value)| Self { tag, value })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CellAdjust {
    pub line_height: f32,
    pub cell_width: f32,
    pub baseline_offset: f32,
    pub underline_offset: f32,
    pub underline_thickness: f32,
}

impl Default for CellAdjust {
    fn default() -> Self {
        Self {
            line_height: 1.0,
            cell_width: 1.0,
            baseline_offset: 0.0,
            underline_offset: 0.0,
            underline_thickness: 0.0,
        }
    }
}

impl CellAdjust {
    fn scaled(&self, scale: f32) -> Self {
        Self {
            baseline_offset: self.baseline_offset * scale,
            underline_offset: self.underline_offset * scale,
            underline_thickness: self.underline_thickness * scale,
            ..*self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellPlacement {
    pub natural_width: u32,
    pub inset: i32,
    pub underline_stroke: u32,
}

/// The pixel rows of a cell that ASCII letters and digits and the tab bar's own punctuation use,
/// without the space above and below them. Accents on capitals reach into that space, so tightened rows beside a notch can cut them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextSpan {
    pub top: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CellChange {
    Equivalent,
    UnderlineOnly,
    GlyphPlacement,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FontOptions {
    pub family: Option<String>,
    /// Families for one style each, taking that style's face from `family`'s
    /// place. A style without one keeps `family`'s face.
    pub bold_family: Option<String>,
    pub italic_family: Option<String>,
    pub bold_italic_family: Option<String>,
    pub size: f32,
    pub system_fonts: bool,
    pub ligatures: bool,
    pub weight: u16,
    pub features: Vec<FontFeature>,
    pub cell: CellAdjust,
    /// The font of button labels and that of pane titles. `None` draws them in cells like other
    /// text. Skipped then, so a native resume record without them keeps its bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buttons: Option<LabelFont>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub titles: Option<LabelFont>,
}

impl FontOptions {
    /// The family set for `style` alone, if any.
    fn style_family(&self, style: FaceStyle) -> Option<&str> {
        match style {
            FaceStyle::Regular => None,
            FaceStyle::Bold => self.bold_family.as_deref(),
            FaceStyle::Italic => self.italic_family.as_deref(),
            FaceStyle::BoldItalic => self.bold_italic_family.as_deref(),
        }
    }
}

impl Default for FontOptions {
    fn default() -> Self {
        Self {
            family: None,
            bold_family: None,
            italic_family: None,
            bold_italic_family: None,
            size: DEFAULT_FONT_SIZE,
            system_fonts: true,
            ligatures: DEFAULT_LIGATURES,
            weight: DEFAULT_FONT_WEIGHT,
            features: Vec::new(),
            cell: CellAdjust::default(),
            buttons: None,
            titles: None,
        }
    }
}

pub fn points_to_pixels(points: f32) -> f32 {
    points * PIXELS_PER_INCH / POINTS_PER_INCH
}

impl FontOptions {
    pub fn scaled(&self, scale: f64) -> Self {
        Self {
            size: self.size * scale as f32,
            cell: self.cell.scaled(scale as f32),
            buttons: self.buttons.as_ref().map(|font| font.scaled(scale as f32)),
            titles: self.titles.as_ref().map(|font| font.scaled(scale as f32)),
            ..self.clone()
        }
    }

    pub fn stack(&self, scale: f64) -> Result<FontStack> {
        FontStack::build(&self.scaled(scale))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShapedGlyph {
    pub cell: usize,
    pub span: usize,
    pub glyph: GlyphId,
    pub dx: i32,
    pub dy: i32,
    pub advance: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Shaping {
    Run,
    Cluster,
}

pub enum ClusterRaster {
    Sprite(GlyphBitmap),
    Blank,
    Uncovered,
}

pub fn script_of(text: &str) -> Script {
    text.chars().find_map(own_script).unwrap_or(Script::Common)
}

/// The script of a character that belongs to only one, unlike punctuation and most marks.
fn own_script(character: char) -> Option<Script> {
    let script = character.script();
    (!matches!(script, Script::Common | Script::Inherited | Script::Unknown)).then_some(script)
}

pub fn is_joining_control(character: char) -> bool {
    matches!(character,
        '\u{ad}' | '\u{34f}' | '\u{feff}'
        | '\u{200b}'..='\u{200d}'
        | '\u{2060}'..='\u{2064}'
        | '\u{fe00}'..='\u{fe0f}'
        | '\u{e0020}'..='\u{e007f}'
        | '\u{e0100}'..='\u{e01ef}')
}

pub fn wants_color(text: &str) -> bool {
    let mut zwj = false;
    let mut pictographic = false;
    for character in text.chars() {
        match character {
            '\u{fe0f}'
            | '\u{1f1e6}'..='\u{1f1ff}'
            | '\u{1f3fb}'..='\u{1f3ff}'
            | '\u{e0020}'..='\u{e007f}' => return true,
            '\u{200d}' => zwj = true,
            '\u{1f000}'..='\u{1faff}' => pictographic = true,
            _ => {},
        }
    }
    zwj && pictographic
}

type ShapedRuns = HashMap<(FontId, Shaping), HashMap<String, Rc<[ShapedGlyph]>>>;

pub struct FontStack {
    faces: Vec<FontRef<'static>>,
    coords: Vec<Vec<i16>>,
    color_capable: Vec<bool>,
    primary: [FontId; 4],
    /// Whether `primary` comes from the requested family and not from the embedded fonts.
    named_primary: bool,
    /// Faces from the families set for one style each, tried before that
    /// style's primary face.
    styled: [Option<StyleFace>; 4],
    fallbacks: Vec<FontId>,
    size: f32,
    weight: u16,
    features: Vec<FontFeature>,
    shapes: bool,
    metrics: CellMetrics,
    placement: CellPlacement,
    /// How far the characters of [`TextSpan`] reach above and below the baseline in any style, if
    /// the primary faces have outlines for them.
    letters: Option<(f32, f32)>,
    labels: labels::Labels,
    context: ScaleContext,
    shaping: ShapeContext,
    discovery: Option<Discovery>,
    missing: Vec<String>,
    files: HashMap<PathBuf, &'static [u8]>,
    loaded: HashMap<(PathBuf, u32, u16), FontId>,
    resolved: HashMap<(FaceStyle, char), Option<Glyph>>,
    cluster_fonts: HashMap<FaceStyle, HashMap<String, Option<FontId>>>,
    shaped: ShapedRuns,
    /// Total shaped entries (runs and clusters) kept before the next miss
    /// clears them all; see `FontStack::fit_shaped_runs`.
    shaped_capacity: usize,
    discovery_queries: usize,
}

impl FontStack {
    pub(crate) fn is_missing(&self, family: &str) -> bool {
        self.missing
            .iter()
            .any(|name| name.eq_ignore_ascii_case(family))
    }

    fn missing_family(&mut self, family: &str) {
        if !self.is_missing(family) {
            self.missing.push(family.to_owned());
        }
    }

    pub(crate) fn needs_discovery(&self) -> bool {
        self.discovery.is_none() || !self.missing.is_empty()
    }

    // Only the window reports these. Compact panes and scale changes build extra stacks.
    pub(crate) fn report_missing(&self, system_fonts: bool) {
        for family in &self.missing {
            if !system_fonts {
                report!("font family {family:?} is not looked up: system_fonts is off; using fallback fonts");
            } else if self.discovery.is_none() {
                report!("font family {family:?} could not be looked up: system font discovery unavailable; using fallback fonts");
            } else {
                report!("no font family named {family:?} resolved; using fallback fonts");
            }
        }
    }

    pub fn build(options: &FontOptions) -> Result<Self> {
        let discovery = if options.system_fonts {
            Discovery::open()
        } else {
            None
        };
        Self::assemble(options, discovery)
    }

    fn assemble(options: &FontOptions, discovery: Option<Discovery>) -> Result<Self> {
        Self::assemble_with_emoji(options, discovery, EMOJI)
    }

    fn assemble_with_emoji(
        options: &FontOptions,
        discovery: Option<Discovery>,
        emoji: Option<&'static [u8]>,
    ) -> Result<Self> {
        let size = options.size;
        if !(size.is_finite() && (MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(&size)) {
            return Err(anyhow!("font size {} is out of range", size));
        }

        let faces = vec![
            face(REGULAR, "IosevkaTerm-Regular")?,
            face(BOLD, "IosevkaTerm-Bold")?,
            face(ITALIC, "IosevkaTerm-Italic")?,
            face(BOLD_ITALIC, "IosevkaTerm-BoldItalic")?,
            face(CJK, "NotoSansMonoCJK-Regular")?,
            match emoji {
                Some(emoji) => face(emoji, "NotoColorEmoji")?,
                None => face(SYMBOLS, "SymbolsNerdFontMono-Regular")?,
            },
            face(SYMBOLS, "SymbolsNerdFontMono-Regular")?,
        ];
        let color_capable: Vec<bool> = faces.iter().map(is_color_capable).collect();
        let coords = vec![Vec::new(); faces.len()];
        let embedded_primary = embedded_faces_for(options.weight);
        let features = effective_features(&options.features, options.ligatures);
        let (metrics, placement) = derive_metrics(&faces[0], &[], size, &options.cell);

        let mut stack = Self {
            faces,
            coords,
            color_capable,
            primary: embedded_primary,
            named_primary: false,
            styled: [None; 4],
            fallbacks: match emoji {
                Some(_) => vec![FontId(4), EMOJI_FONT, SYMBOLS_FONT],
                None => vec![FontId(4), SYMBOLS_FONT],
            },
            size,
            weight: options.weight,
            shapes: options.ligatures || !features.is_empty(),
            features,
            metrics,
            placement,
            letters: None,
            labels: labels::Labels::default(),
            context: ScaleContext::new(),
            shaping: ShapeContext::new(),
            discovery,
            missing: Vec::new(),
            files: HashMap::new(),
            loaded: HashMap::new(),
            resolved: HashMap::new(),
            cluster_fonts: HashMap::new(),
            shaped: HashMap::new(),
            shaped_capacity: MIN_SHAPED_RUNS,
            discovery_queries: 0,
        };

        if let Some(family) = &options.family {
            if let Some(primary) = stack.requested_family(family) {
                stack.primary = primary;
                stack.named_primary = true;
            } else {
                stack.missing_family(family);
            }
        }
        stack.adopt_system_emoji();

        let regular = stack.primary[0].0;
        let (metrics, placement) = derive_metrics(
            &stack.faces[regular],
            &stack.coords[regular],
            size,
            &options.cell,
        );
        stack.metrics = metrics;
        stack.placement = placement;
        stack.styled = stack.requested_styles(options);
        stack.load_labels(options);
        stack.letters = stack.measure_letters();
        stack.report_unprovided_features(&options.features);
        Ok(stack)
    }

    /// Requested feature tags, in first-seen order without duplicates, that the
    /// regular primary face does not list in its GSUB/GPOS (or AAT) tables. Such a
    /// tag is accepted but cannot change what that face draws.
    pub(crate) fn unprovided_features(&self, requested: &[FontFeature]) -> Vec<[u8; 4]> {
        let face = &self.faces[self.primary_of(FaceStyle::Regular).0];
        let provided: Vec<swash::Tag> = face.features().map(|feature| feature.tag()).collect();
        let mut missing: Vec<[u8; 4]> = Vec::new();
        for feature in requested {
            if !provided.contains(&swash::tag_from_bytes(&feature.tag))
                && !missing.contains(&feature.tag)
            {
                missing.push(feature.tag);
            }
        }
        missing
    }

    /// Explains a feature setting with no visible effect instead of leaving it silent.
    /// Uses the original requests, never the features forced off by `ligatures false`.
    pub(super) fn report_unprovided_features(&self, requested: &[FontFeature]) {
        let missing = self.unprovided_features(requested);
        if missing.is_empty() {
            return;
        }
        let names: Vec<String> = missing
            .iter()
            .map(|tag| format!("{:?}", String::from_utf8_lossy(tag)))
            .collect();
        log::info!(
            "native terminal font_features: the primary font does not provide {}; \
             those entries have no effect with this font",
            names.join(", ")
        );
    }

    /// Spacing changes keep face/coverage discovery and independent cluster shaping.
    /// This is infallible: it uses only faces and normalized coordinates already loaded.
    pub(crate) fn update_cell(&mut self, cell: &CellAdjust) -> CellChange {
        let regular = self.primary[0].0;
        let (metrics, placement) =
            derive_metrics(&self.faces[regular], &self.coords[regular], self.size, cell);
        let old_metrics = self.metrics;
        let old_placement = self.placement;
        let old_styled = self.styled;
        self.metrics = metrics;
        self.placement = placement;
        self.styled = self.styled.map(|styled| {
            styled.map(|face| StyleFace {
                in_cell: self.shares_cell(face.font, cell),
                ..face
            })
        });
        let style_changed = old_styled != self.styled;
        // Label fonts move only with the cell, which is a change of glyph placement below.
        if self.place_labels() || style_changed {
            self.letters = self.measure_letters();
        }
        if old_metrics.width != metrics.width || style_changed {
            // Runs include cell-relative offsets; clusters are shaped at natural size.
            self.shaped
                .retain(|(_, shaping), _| *shaping == Shaping::Cluster);
        }
        let old_glyph_metrics = CellMetrics {
            underline_top: metrics.underline_top,
            ..old_metrics
        };
        let old_glyph_placement = CellPlacement {
            underline_stroke: placement.underline_stroke,
            ..old_placement
        };
        if style_changed || old_glyph_metrics != metrics || old_glyph_placement != placement {
            CellChange::GlyphPlacement
        } else if old_metrics != metrics || old_placement != placement {
            CellChange::UnderlineOnly
        } else {
            CellChange::Equivalent
        }
    }

    pub(crate) fn scaled_metrics(&self, size: f32, cell: &CellAdjust) -> CellMetrics {
        let regular = self.primary[0].0;
        derive_metrics(
            &self.faces[regular],
            &self.coords[regular],
            size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE),
            cell,
        )
        .0
    }
    pub fn metrics(&self) -> CellMetrics {
        self.metrics
    }

    pub fn placement(&self) -> CellPlacement {
        self.placement
    }

    /// The rows of the cell that [`TextSpan`] covers, or all of them if that is unknown.
    pub fn text_span(&self) -> TextSpan {
        let CellMetrics {
            baseline, height, ..
        } = self.metrics;
        let Some((above, below)) = self.letters else {
            return TextSpan { top: 0, height };
        };
        let top = baseline
            .saturating_sub(above.ceil() as u32)
            .min(height.saturating_sub(1));
        let bottom = (baseline + below.ceil() as u32).clamp(top + 1, height.max(top + 1));
        TextSpan {
            top,
            height: bottom - top,
        }
    }

    /// Measures every style's face: tab titles are bold, and a bold face can reach higher than
    /// the regular one. Labels can have a font of their own.
    fn measure_letters(&mut self) -> Option<(f32, f32)> {
        let faces = FaceStyle::ALL.map(|style| self.primary_of(style));
        [self.reach_of(&faces, self.size), self.label_reach()]
            .into_iter()
            .flatten()
            .reduce(farthest)
    }

    /// How far the letters of any of these faces reach above and below their baseline.
    fn reach_of(&mut self, faces: &[FontId], size: f32) -> Option<(f32, f32)> {
        let mut faces: Vec<usize> = faces.iter().map(|font| font.0).collect();
        faces.sort_unstable();
        faces.dedup();
        faces
            .into_iter()
            .filter_map(|index| {
                let letters = ('0'..='9')
                    .chain('A'..='Z')
                    .chain('a'..='z')
                    // The tab bar writes `[!]`, `(FULLSCREEN)` and `+` itself.
                    .chain("()[]!+".chars());
                self.reach(index, size, letters)
            })
            .reduce(farthest)
    }

    fn reach(
        &mut self,
        index: usize,
        size: f32,
        letters: impl Iterator<Item = char>,
    ) -> Option<(f32, f32)> {
        let font = self.faces[index];
        let mut scaler = self
            .context
            .builder(font)
            .size(size)
            .hint(false)
            .normalized_coords(self.coords[index].iter())
            .build();
        let charmap = font.charmap();
        letters
            .filter_map(|letter| scaler.scale_outline(charmap.map(letter)))
            .map(|outline| outline.bounds())
            .filter(|bounds| !bounds.is_empty())
            .map(|bounds| (bounds.max.y, -bounds.min.y))
            .reduce(farthest)
    }

    pub fn shapes_runs(&self) -> bool {
        self.shapes
    }

    fn request(&self, style: FaceStyle) -> FaceRequest {
        FaceRequest::weighted(style, self.weight)
    }

    /// The face text of `style` is shaped and drawn in: the style's own
    /// family when that shares the cell, else the main family's face.
    pub fn primary_of(&self, style: FaceStyle) -> FontId {
        match self.styled[style.index()] {
            Some(styled) if styled.in_cell => styled.font,
            _ => self.primary[style.index()],
        }
    }
}

/// The larger reach in each direction.
fn farthest((above, below): (f32, f32), (up, down): (f32, f32)) -> (f32, f32) {
    (above.max(up), below.max(down))
}

fn derive_metrics(
    font: &FontRef<'static>,
    coords: &[i16],
    size: f32,
    adjust: &CellAdjust,
) -> (CellMetrics, CellPlacement) {
    let metrics = font.metrics(coords).scale(size);
    let advance = font
        .glyph_metrics(coords)
        .scale(size)
        .advance_width(font.charmap().map('M'));

    let natural_width = advance.round().max(1.0) as u32;
    let natural_height = (metrics.ascent + metrics.descent + metrics.leading)
        .round()
        .max(1.0) as u32;
    let natural_baseline = (metrics.ascent + metrics.leading / 2.0)
        .round()
        .clamp(1.0, natural_height as f32) as i32;

    let width = scaled_cell(natural_width, adjust.cell_width);
    let height = scaled_cell(natural_height, adjust.line_height);
    let added = height as i32 - natural_height as i32;
    let baseline = (natural_baseline + added.div_euclid(2) + adjust.baseline_offset.round() as i32)
        .clamp(1, height as i32) as u32;
    let stroke = metrics.stroke_size.round().max(1.0) as u32;
    let underline_stroke =
        (stroke as i32 + adjust.underline_thickness.round() as i32).clamp(1, height as i32) as u32;

    let underline_top = ((baseline as f32 - metrics.underline_offset).round()
        + adjust.underline_offset.round())
    .clamp(0.0, (height - underline_stroke.min(height)) as f32) as u32;
    let strikeout_top = (baseline as f32 - metrics.strikeout_offset)
        .round()
        .clamp(0.0, (height - stroke.min(height)) as f32) as u32;

    (
        CellMetrics {
            width,
            height,
            baseline,
            underline_top,
            strikeout_top,
            stroke,
        },
        CellPlacement {
            natural_width,
            inset: (width as i32 - natural_width as i32).div_euclid(2),
            underline_stroke,
        },
    )
}

fn scaled_cell(natural: u32, scale: f32) -> u32 {
    if !scale.is_finite() || scale == 1.0 {
        return natural.max(1);
    }
    (natural as f32 * scale).round().max(1.0) as u32
}

#[cfg(test)]
pub(crate) mod test_helpers;

#[cfg(test)]
mod tests;
