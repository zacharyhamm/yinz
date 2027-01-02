use std::collections::BTreeMap;
use std::rc::Rc;

use sixel_tokenizer::{ColorCoordinateSystem, Parser, SixelEvent};
use yinz_types::structured_render::{PaneRect, MAX_SIXEL_DIMENSION, MAX_SIXEL_RGBA_BYTES};

use crate::emulation::color;
use crate::emulation::damage::Span;
use crate::emulation::kitty::Image;

const MAX_CHUNKS: usize = 256;
const MAX_REPEAT: usize = MAX_SIXEL_DIMENSION;
const BAND: usize = 6;

const DEFAULT_REGISTERS: [[usize; 3]; 16] = [
    [0, 0, 0],
    [20, 20, 80],
    [80, 13, 13],
    [20, 80, 20],
    [80, 20, 80],
    [20, 80, 80],
    [80, 80, 20],
    [53, 53, 53],
    [26, 26, 26],
    [33, 33, 60],
    [60, 26, 26],
    [33, 60, 33],
    [60, 33, 60],
    [33, 60, 60],
    [60, 60, 33],
    [80, 80, 80],
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellSize {
    pub width: u32,
    pub height: u32,
}

impl CellSize {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width: width.max(1),
            height: height.max(1),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl PixelRect {
    fn pane_content(pane: &PaneRect, cell: CellSize) -> Self {
        Self {
            x: u32::from(pane.content_x()).saturating_mul(cell.width),
            y: u32::from(pane.content_y()).saturating_mul(cell.height),
            width: u32::from(pane.content_cols()).saturating_mul(cell.width),
            height: u32::from(pane.content_rows()).saturating_mul(cell.height),
        }
    }

    fn right(&self) -> u32 {
        self.x.saturating_add(self.width)
    }

    fn bottom(&self) -> u32 {
        self.y.saturating_add(self.height)
    }

    fn intersection(&self, other: &PixelRect) -> Option<PixelRect> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right <= x || bottom <= y {
            return None;
        }
        Some(PixelRect {
            x,
            y,
            width: right - x,
            height: bottom - y,
        })
    }
}

impl Span {
    fn rect(&self, cell: CellSize) -> PixelRect {
        let x = (self.left as u32).saturating_mul(cell.width);
        let right = (self.right as u32)
            .saturating_add(1)
            .saturating_mul(cell.width);
        PixelRect {
            x,
            y: (self.line as u32).saturating_mul(cell.height),
            width: right.saturating_sub(x),
            height: cell.height,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Chunk {
    pub id: u64,
    pub cell_x: usize,
    pub cell_y: usize,
    pub width: u32,
    pub height: u32,
    pub revision: u64,
    pub image: Rc<Image>,
    /// Count on the first partial erase. Replacing the whole image needs no scan.
    painted: Option<usize>,
}

impl Chunk {
    pub fn rect(&self, cell: CellSize) -> PixelRect {
        PixelRect {
            x: (self.cell_x as u32).saturating_mul(cell.width),
            y: (self.cell_y as u32).saturating_mul(cell.height),
            width: self.width,
            height: self.height,
        }
    }

    fn erase(&mut self, overlap: PixelRect, origin: PixelRect, revision: u64) {
        let local_x = (overlap.x - origin.x) as usize;
        let local_y = (overlap.y - origin.y) as usize;
        let stride = self.width as usize;
        let image = Rc::make_mut(&mut self.image);
        let painted = self.painted.get_or_insert_with(|| {
            image
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|pixel| pixel[3] != 0)
                .count()
        });

        for row in local_y..local_y + overlap.height as usize {
            let start = (row * stride + local_x) * 4;
            let end = start + overlap.width as usize * 4;
            for pixel in image.pixels[start..end].as_chunks_mut::<4>().0 {
                if pixel[3] != 0 {
                    *painted -= 1;
                }
                pixel.copy_from_slice(&[0, 0, 0, 0]);
            }
        }
        self.revision = revision;
    }
}

#[derive(Clone)]
pub struct Sixels {
    chunks: BTreeMap<u64, Chunk>,
    pending: Vec<(usize, usize, Image)>,
    cell: CellSize,
    next_id: u64,
    revisions: u64,
    stamp: u64,
}

impl Sixels {
    pub fn new(cell: CellSize) -> Self {
        Self {
            chunks: BTreeMap::new(),
            pending: Vec::new(),
            cell,
            next_id: 0,
            revisions: 0,
            stamp: 0,
        }
    }

    pub fn stamp(&self) -> u64 {
        self.stamp
    }

    pub fn set_cell_size(&mut self, cell: CellSize) {
        if cell == self.cell {
            return;
        }
        self.cell = cell;
        self.clear();
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty() && self.pending.is_empty()
    }

    #[cfg(test)]
    pub fn cell_size(&self) -> CellSize {
        self.cell
    }

    pub fn chunks(&self) -> impl Iterator<Item = &Chunk> {
        self.chunks.values()
    }

    pub fn resident_ids(&self) -> Vec<u64> {
        self.chunks.keys().copied().collect()
    }

    pub fn clear(&mut self) {
        self.stamp += 1;
        self.chunks.clear();
        self.pending.clear();
    }

    pub fn execute(&mut self, payload: &[u8], cursor: (usize, usize)) -> bool {
        self.decode_chunk(payload, Some((cursor.1, cursor.0)))
    }

    /// Validate every raster, staging it for painting only when its anchor has an owner.
    pub(super) fn decode_chunk(&mut self, payload: &[u8], anchor: Option<(usize, usize)>) -> bool {
        let Some((x, y)) = anchor else {
            return Raster::parse(payload, None).is_some();
        };
        let Some(image) = decode(payload) else {
            return false;
        };
        self.pending.push((x, y, image));
        true
    }

    pub(super) fn retain_chunks(&mut self, owned: impl Fn(usize, usize) -> bool) {
        let before = self.chunks.len();
        self.chunks.retain(|_, c| owned(c.cell_x, c.cell_y));
        if self.chunks.len() != before {
            self.stamp += 1;
        }
    }

    pub fn cut_spans(&mut self, spans: &[Span]) {
        if self.chunks.is_empty() {
            return;
        }
        for span in spans {
            let rect = span.rect(self.cell);
            self.cut(|_| Some(rect));
        }
    }

    pub fn commit<'a>(&mut self, owner_at: impl Fn(usize, usize) -> Option<&'a PaneRect>) {
        let pending = std::mem::take(&mut self.pending);
        for (cell_x, cell_y, image) in pending {
            self.next_id += 1;
            self.revisions += 1;
            self.stamp += 1;
            let chunk = Chunk {
                id: self.next_id,
                cell_x,
                cell_y,
                width: image.width,
                height: image.height,
                revision: self.revisions,
                image: Rc::new(image),
                painted: None,
            };
            let rect = chunk.rect(self.cell);
            if let Some(owner) = owner_at(cell_x, cell_y) {
                let visible = rect.intersection(&PixelRect::pane_content(owner, self.cell));
                self.cut(|old| {
                    // The same pane replaces hidden pixels too, even at a smaller viewer cell size.
                    if owner_at(old.cell_x, old.cell_y)
                        .is_some_and(|pane| std::ptr::eq(pane, owner))
                    {
                        Some(rect)
                    } else {
                        visible
                    }
                });
            } else {
                self.cut(|_| Some(rect));
            }
            self.chunks.insert(chunk.id, chunk);
            while self.chunks.len() > MAX_CHUNKS {
                let oldest = *self.chunks.keys().next().unwrap_or(&0);
                self.chunks.remove(&oldest);
            }
        }
    }

    fn cut(&mut self, damage: impl Fn(&Chunk) -> Option<PixelRect>) {
        let cell = self.cell;
        let mut revisions = self.revisions;
        self.chunks.retain(|_, chunk| {
            let origin = chunk.rect(cell);
            let Some(overlap) = damage(chunk).and_then(|rect| origin.intersection(&rect)) else {
                return true;
            };
            revisions += 1;
            // Full replacements can retire the old chunk immediately. Erasing
            // it first would copy and clear pixels still held by a scene.
            // Text damage runs before commit. A pending replacement at the
            // identical anchor belongs to the same pane, so it also replaces
            // every pixel outside the visible crop.
            if overlap == origin
                || self.pending.iter().any(|(x, y, image)| {
                    (*x, *y) == (chunk.cell_x, chunk.cell_y)
                        && image.width >= chunk.width
                        && image.height >= chunk.height
                })
            {
                return false;
            }
            chunk.erase(overlap, origin, revisions);
            chunk.painted != Some(0)
        });
        if revisions != self.revisions {
            self.stamp += 1;
        }
        self.revisions = revisions;
    }
}

pub fn decode(payload: &[u8]) -> Option<Image> {
    let mut pixels = RasterPixels::new();
    let (width, height) = Raster::parse(payload, Some(&mut pixels))?;
    Some(pixels.into_image(width, height))
}

#[derive(Default)]
struct Raster<'a> {
    x: usize,
    band_y: usize,
    painted_width: usize,
    painted_height: usize,
    declared: Option<(usize, usize)>,
    refused: bool,
    pixels: Option<&'a mut RasterPixels>,
}

impl<'a> Raster<'a> {
    fn parse(payload: &[u8], pixels: Option<&'a mut RasterPixels>) -> Option<(usize, usize)> {
        let mut raster = Self {
            pixels,
            ..Default::default()
        };
        let mut parser = Parser::new();
        for byte in payload.iter().chain(b"\x1b\\") {
            parser.advance(byte, |event| raster.event(event));
            if raster.refused {
                return None;
            }
        }
        let (width, height) = raster
            .declared
            .unwrap_or((raster.painted_width, raster.painted_height));
        (width > 0 && height > 0 && Self::valid_size(width, height)).then_some((width, height))
    }

    fn event(&mut self, event: SixelEvent) {
        if self.refused {
            return;
        }
        match event {
            SixelEvent::Dcs {
                transparent_background,
                ..
            } => {
                if transparent_background == Some(1)
                    && let Some(pixels) = &mut self.pixels
                {
                    pixels.background = [0, 0, 0, 0];
                }
            },
            SixelEvent::RasterAttribute {
                ph: Some(width),
                pv: Some(height),
                ..
            } => {
                self.refused |= !Self::valid_size(width, height);
                if !self.refused
                    && let Some(pixels) = &mut self.pixels
                {
                    pixels.declare(width, height);
                }
                self.declared = Some((width, height));
            },
            SixelEvent::RasterAttribute { .. } => {},
            SixelEvent::ColorIntroducer {
                color_number,
                color_coordinate_system,
            } => {
                if let Some(pixels) = &mut self.pixels {
                    if let Some(system) = color_coordinate_system {
                        pixels.registers.insert(color_number, resolve(system));
                    }
                    let [r, g, b] = pixels
                        .registers
                        .get(&color_number)
                        .copied()
                        .unwrap_or([0; 3]);
                    pixels.color = [r, g, b, 255];
                }
            },
            SixelEvent::Data { byte } => self.data(byte, 1),
            SixelEvent::Repeat {
                repeat_count,
                byte_to_repeat,
            } => self.data(byte_to_repeat, repeat_count.min(MAX_REPEAT)),
            SixelEvent::GotoBeginningOfLine => self.x = 0,
            SixelEvent::GotoNextLine => {
                self.x = 0;
                self.band_y = (self.band_y + BAND).min(MAX_SIXEL_DIMENSION);
            },
            SixelEvent::End | SixelEvent::UnknownSequence(_) => {},
        }
    }

    fn valid_size(width: usize, height: usize) -> bool {
        if width == 0 || height == 0 || width > MAX_SIXEL_DIMENSION || height > MAX_SIXEL_DIMENSION
        {
            report!("refusing a sixel image of {}x{} px", width, height);
            return false;
        }
        if width * height * 4 > MAX_SIXEL_RGBA_BYTES {
            report!("refusing a sixel image of {} bytes", width * height * 4);
            return false;
        }
        true
    }

    fn data(&mut self, byte: u8, count: usize) {
        if !(0x3f..=0x7e).contains(&byte) {
            return;
        }
        let start = self.x;
        self.x = (start + count).min(MAX_SIXEL_DIMENSION);
        let (width, height) = self
            .declared
            .unwrap_or((MAX_SIXEL_DIMENSION, MAX_SIXEL_DIMENSION));
        // Blank columns advance the cursor. Only set bits inside the raster
        // contribute to the inferred dimensions, even when discarding pixels.
        let end = self.x.min(width);
        let bits = byte - 0x3f;
        if bits == 0 || start >= end {
            return;
        }
        for bit in 0..BAND.min(height.saturating_sub(self.band_y)) {
            if bits & (1 << bit) != 0 {
                let y = self.band_y + bit;
                self.painted_width = self.painted_width.max(end);
                self.painted_height = self.painted_height.max(y + 1);
                if let Some(pixels) = &mut self.pixels {
                    pixels.paint_run(y, start, end);
                }
            }
        }
    }
}

struct RasterPixels {
    registers: BTreeMap<u16, [u8; 3]>,
    color: [u8; 4],
    rows: Vec<Vec<[u8; 4]>>,
    // A size declared before painting lets us draw into the final allocation.
    canvas: Option<(usize, Vec<[u8; 4]>)>,
    background: [u8; 4],
}

impl RasterPixels {
    fn new() -> Self {
        let [red, green, blue] = color::DEFAULT_BACKGROUND;
        Self {
            registers: default_registers(),
            color: [0, 0, 0, 255],
            rows: Vec::new(),
            canvas: None,
            background: [red, green, blue, 255],
        }
    }

    fn declare(&mut self, width: usize, height: usize) {
        if let Some((stride, canvas)) = self.canvas.take() {
            if stride == width {
                self.canvas = Some((stride, canvas));
            } else {
                // A later declaration can crop, extend, or change the stride.
                // Preserve the old rows until the final dimensions are known.
                self.rows = canvas.chunks(stride).map(<[_]>::to_vec).collect();
            }
        } else if self.rows.is_empty() {
            // Initialize gaps as we go. In particular, avoid painting a
            // background underneath a run which already fills the row.
            let pixels = Vec::with_capacity(width * height);
            self.canvas = Some((width, pixels));
        }
    }

    fn paint_run(&mut self, y: usize, start: usize, end: usize) {
        if let Some((width, pixels)) = &mut self.canvas {
            let offset = y * *width;
            let (start, end) = (offset + start, offset + end);
            if pixels.len() < start {
                pixels.resize(start, self.background);
            }
            let existing = end.min(pixels.len());
            pixels[start..existing].fill(self.color);
            if pixels.len() < end {
                pixels.resize(end, self.color);
            }
            return;
        }
        while self.rows.len() <= y {
            self.rows.push(Vec::new());
        }
        let row = &mut self.rows[y];
        if row.len() < end {
            row.resize(end, self.background);
        }
        row[start..end].fill(self.color);
    }

    fn into_image(self, width: usize, height: usize) -> Image {
        if let Some((_, mut canvas)) = self.canvas {
            canvas.resize(width * height, self.background);
            // A second declaration can crop away most of the original rows.
            // The chunk keeps this allocation for as long as it is visible.
            if canvas.capacity() > 2 * canvas.len() {
                canvas.shrink_to_fit();
            }
            return Image {
                width: width as u32,
                height: height as u32,
                pixels: canvas.into_flattened(),
            };
        }
        // A raster declaration can arrive after the pixels. Clip each
        // painted row to the final width and fill only the unpainted tail.
        let mut pixels = Vec::with_capacity(width * height);
        for row in self.rows.into_iter().take(height) {
            let end = pixels.len() + width;
            pixels.extend_from_slice(&row[..width.min(row.len())]);
            pixels.resize(end, self.background);
        }
        pixels.resize(width * height, self.background);

        Image {
            width: width as u32,
            height: height as u32,
            pixels: pixels.into_flattened(),
        }
    }
}

fn default_registers() -> BTreeMap<u16, [u8; 3]> {
    DEFAULT_REGISTERS
        .iter()
        .enumerate()
        .map(|(register, [red, green, blue])| {
            (
                register as u16,
                [percent(*red), percent(*green), percent(*blue)],
            )
        })
        .collect()
}

fn resolve(system: ColorCoordinateSystem) -> [u8; 3] {
    match system {
        ColorCoordinateSystem::RGB(red, green, blue) => {
            [percent(red), percent(green), percent(blue)]
        },
        ColorCoordinateSystem::HLS(hue, lightness, saturation) => {
            hls_to_rgb(hue, lightness, saturation)
        },
    }
}

fn percent(value: usize) -> u8 {
    ((value.min(100) * 255 + 50) / 100) as u8
}

fn hls_to_rgb(hue: usize, lightness: usize, saturation: usize) -> [u8; 3] {
    let hue = ((hue % 360) + 240) % 360;
    let lightness = lightness.min(100) as f32 / 100.0;
    let saturation = saturation.min(100) as f32 / 100.0;

    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let sector = hue as f32 / 60.0;
    let second = chroma * (1.0 - (sector % 2.0 - 1.0).abs());
    let (red, green, blue) = match hue / 60 {
        0 => (chroma, second, 0.0),
        1 => (second, chroma, 0.0),
        2 => (0.0, chroma, second),
        3 => (0.0, second, chroma),
        4 => (second, 0.0, chroma),
        _ => (chroma, 0.0, second),
    };
    let base = lightness - chroma / 2.0;

    [
        channel(red + base),
        channel(green + base),
        channel(blue + base),
    ]
}

fn channel(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
#[path = "unit/sixel_tests.rs"]
mod tests;
