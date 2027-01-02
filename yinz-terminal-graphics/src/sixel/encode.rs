//! Encode six rows at a time, keeping only the columns that use each colour.
use super::{Pixel, PixelRect, SixelImage};
use crate::parallel;
use std::fmt::Write;

#[derive(Debug, Clone)]
pub(super) struct Raster {
    // sixel-image owns the palette, background mode and aspect ratio. Keeping
    // the rows separate lets it write just the header for any crop or resize.
    pub(super) header: SixelImage,
    pub(super) pixels: Vec<Vec<Pixel>>,
}

impl Raster {
    pub(super) fn new(mut image: SixelImage) -> Self {
        let pixels = std::mem::take(&mut image.pixels);
        Self {
            header: image,
            pixels,
        }
    }

    pub(super) fn pixel_size(&self) -> (usize, usize) {
        (self.pixels.len(), self.pixels.first().map_or(0, Vec::len))
    }

    pub(super) fn serialize(&self, pixels: &[Vec<Pixel>], rect: PixelRect) -> String {
        let mut out = self.header.serialize_range(0, 0, rect.width, rect.height);
        // Insert the pixel bands before the string terminator.
        const END: &str = "\x1b\\";
        debug_assert!(out.ends_with(END));
        out.truncate(out.len() - END.len());
        // Bands reset the column and select their own colours, so they can
        // be encoded independently. Keep the header and terminator singular.
        let height = rect.height.min(pixels.len());
        let bands = height.div_ceil(6);
        let workers = parallel::workers(height.saturating_mul(rect.width), 512 * 1024).min(bands);
        let encode = |out: &mut String, bands: std::ops::Range<usize>| {
            let mut encoder = BandEncoder::default();
            for band in bands {
                let offset = band * 6;
                if offset > 0 {
                    out.push('-');
                }
                let top = rect.y as usize + offset;
                let height = (rect.height - offset).min(6);
                let rows = &pixels[top.min(pixels.len())..(top + height).min(pixels.len())];
                // A full band stops at the end of its longest row. A partial
                // band at the crop's bottom is padded to the requested width.
                let width = if height == 6 {
                    let end = rows.iter().map(Vec::len).max().unwrap_or(0);
                    rect.width.min(end.saturating_sub(rect.x))
                } else {
                    rect.width
                };
                encoder.encode(out, rows, rect.x, width);
            }
        };
        if workers < 2 {
            encode(&mut out, 0..bands);
        } else {
            let mut parts = vec![String::new(); workers];
            parallel::for_each(parts.iter_mut().enumerate(), workers, |(i, part)| {
                encode(part, i * bands / workers..(i + 1) * bands / workers);
            });
            out.extend(parts);
        }
        out.push_str(END);
        out
    }
}

// Register numbers are u16. Index them directly, but iterate only those
// that have lit pixels in this band, in the order used by sixel-image.
#[derive(Default)]
struct BandEncoder {
    colours: Vec<Vec<(usize, u8)>>,
    active: Vec<usize>,
    // Column boundaries of runs shared by all six rows.
    boundaries: Vec<usize>,
}

impl BandEncoder {
    fn encode(&mut self, out: &mut String, rows: &[Vec<Pixel>], left: usize, width: usize) {
        // A column can contain at most six colours. Merge the bits directly
        // into each colour's last column instead of allocating a map per column.
        self.boundaries.clear();
        let mut x = 0;
        let mut row_ends = [0; 6];
        while x < width {
            let run = self.boundaries.len();
            self.boundaries.push(x);
            let mut end = width;
            for (bit, row) in rows.iter().enumerate() {
                let Some(pixel) = row.get(left + x) else {
                    continue;
                };
                // A repeat needs just one mask. Shorten the run at the first
                // change in any row, including a ragged row's right edge.
                // Remember long runs above a row of rapidly changing pixels.
                // Otherwise we could rescan the suffix at every column.
                if row_ends[bit] > x {
                    end = end.min(row_ends[bit]);
                } else if end > x + 1 {
                    let rest = &row[left + x + 1..row.len().min(left + end)];
                    let same = rest
                        .iter()
                        .take_while(|p| p.on == pixel.on && (!p.on || p.color == pixel.color));
                    end = x + 1 + same.count();
                    row_ends[bit] = end;
                }
                if !pixel.on {
                    continue;
                }
                let index = usize::from(pixel.color);
                if index >= self.colours.len() {
                    self.colours.resize_with(index + 1, Vec::new);
                }
                let columns = &mut self.colours[index];
                if columns.is_empty() {
                    self.active.push(index);
                }
                if let Some((last, mask)) = columns.last_mut()
                    && *last == run
                {
                    *mask |= 1 << bit;
                } else {
                    columns.push((run, 1 << bit));
                }
            }
            x = end;
        }
        self.boundaries.push(width);
        self.active.sort_unstable();
        for (i, colour) in self.active.drain(..).enumerate() {
            // Drop the columns when the band ends. The next band can use
            // entirely different registers and should not pin this memory.
            let columns = std::mem::take(&mut self.colours[colour]);
            if i != 0 {
                out.push('$');
            }
            write!(out, "#{colour}").unwrap();
            let mut cursor = 0;
            for run in columns.chunk_by(|a, b| a.0 + 1 == b.0 && a.1 == b.1) {
                let (first, mask) = run[0];
                let x = self.boundaries[first];
                repeat(out, x - cursor, 0);
                cursor = self.boundaries[first + run.len()];
                repeat(out, cursor - x, mask);
            }
            repeat(out, width - cursor, 0);
        }
    }
}

fn repeat(out: &mut String, count: usize, mask: u8) {
    let ch = char::from(b'?' + mask);
    match count {
        0 => {},
        1 => out.push(ch),
        2 => {
            out.push(ch);
            out.push(ch);
        },
        _ => write!(out, "!{count}{ch}").unwrap(),
    }
}
