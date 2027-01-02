//! Expand each sixel run a row at a time. The bounds check tracks the cursor
//! and rejects oversized rasters before any growth, including late padding.
use super::{Pixel, SixelBounds, SixelDeserializer, SixelEvent, SixelImage};
use crate::parallel;

#[derive(Debug, Clone)]
pub(super) struct BoundedSixelDecoder {
    pub(super) bounds: SixelBounds,
    header: SixelDeserializer,
    color: u16,
    rows: Vec<Vec<Pixel>>,
}

impl BoundedSixelDecoder {
    pub(super) fn new(max_height: Option<usize>) -> Self {
        Self {
            bounds: SixelBounds::new(max_height),
            header: SixelDeserializer::new(),
            color: 0,
            rows: vec![Vec::new()],
        }
    }

    pub(super) fn handle_event(current: &mut Option<Self>, event: SixelEvent) {
        let Some(decoder) = current else { return };
        if decoder.bounds.advance(event).is_none() {
            *current = None;
            return;
        }
        if decoder.bounds.clipped {
            return;
        }
        match event {
            SixelEvent::Data { byte } => decoder.paint(byte, 1),
            SixelEvent::Repeat {
                repeat_count,
                byte_to_repeat,
            } => {
                decoder.paint(byte_to_repeat, repeat_count);
            },
            SixelEvent::ColorIntroducer {
                color_number,
                color_coordinate_system: None,
            } => {
                decoder.color = color_number;
            },
            SixelEvent::RasterAttribute { pan, pad, ph, pv } => {
                // serialize_range supplies the crop size. Pass only the aspect
                // ratio so the header never allocates another background.
                let _ = decoder.header.handle_event(SixelEvent::RasterAttribute {
                    pan,
                    pad,
                    ph: None,
                    pv: None,
                });
                if !decoder.bounds.transparent {
                    decoder.pad(ph.unwrap_or(0), pv.unwrap_or(0));
                }
            },
            SixelEvent::Dcs { .. } | SixelEvent::ColorIntroducer { .. } => {
                let _ = decoder.header.handle_event(event);
            },
            _ => {},
        }
    }

    fn pad(&mut self, width: usize, height: usize) {
        let background = Pixel {
            on: true,
            color: self.color,
        };
        // Like sixel-image, newly added rows start at least pv pixels wide.
        let existing = self.rows.len();
        if existing < height {
            self.rows.resize_with(height, Vec::new);
        }
        let workers = parallel::workers(
            (height.saturating_sub(existing)) * width.max(height),
            1024 * 1024,
        );
        let group = self.rows.len().div_ceil(workers);
        parallel::for_each(
            self.rows.chunks_mut(group).enumerate(),
            workers,
            |(part, rows)| {
                for (index, row) in rows.iter_mut().enumerate() {
                    let len = if part * group + index < existing {
                        width
                    } else {
                        width.max(height)
                    };
                    if row.len() < len {
                        row.resize(len, background);
                    }
                }
            },
        );
    }

    fn paint(&mut self, byte: u8, count: usize) {
        let bits = byte.saturating_sub(b'?');
        let (end, top) = (self.bounds.x, self.bounds.y);
        if self.rows.len() < top + 6 {
            self.rows.resize_with(top + 6, Vec::new);
        }
        for (bit, row) in self.rows[top..top + 6].iter_mut().enumerate() {
            let pixel = Pixel {
                on: bits & (1 << bit) != 0,
                color: self.color,
            };
            // Zero bits extend the row but never erase a previous colour plane.
            if pixel.on && end - count < row.len() {
                let existing = end.min(row.len());
                row[end - count..existing].fill(pixel);
            }
            if row.len() < end {
                row.resize(end, pixel);
            }
        }
    }

    pub(super) fn finish(mut self) -> Option<SixelImage> {
        let mut image = self.header.create_image().ok()?;
        image.pixels = self.rows;
        Some(image)
    }
}
