//! Pictures in main memory: copies of an app's buffers, and the window drawn from them.
use anyhow::Context;
use smithay::{
    reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_shm},
    utils::{Logical, Point, Rectangle, Size},
    wayland::shm::{with_buffer_contents, BufferData},
};

/// The largest side of a window's picture, for an app that places its surfaces far apart.
pub(crate) const MAX_SIDE: i32 = 8192;

/// Rows of pixels from the top left corner. Each pixel is `0xAARRGGBB`, and its colours are
/// already multiplied by its alpha.
#[derive(Clone, PartialEq, Eq)]
pub struct Picture {
    width: usize,
    height: usize,
    pixels: Vec<u32>,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Picture({}x{})", self.width, self.height)
    }
}

impl Picture {
    /// `pixels` has `width * height` of them.
    pub(crate) fn new(width: usize, height: usize, pixels: Vec<u32>) -> Self {
        debug_assert_eq!(pixels.len(), width * height);
        Self {
            width,
            height,
            pixels,
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    /// Copy a shared memory buffer. A buffer with a scale keeps one pixel for each unit of the
    /// surface, because the output's scale is 1.
    #[expect(
        unsafe_code,
        reason = "Smithay lends the app's memory as a raw pointer, because the app can write to it"
    )]
    pub(crate) fn copy(buffer: &WlBuffer, scale: i32) -> anyhow::Result<Self> {
        with_buffer_contents(buffer, |pool, length, spec| {
            // SAFETY: Smithay maps `length` bytes at `pool` for the duration of this call, and
            // handles a file that the app has made shorter.
            unsafe { Self::copy_pool(pool, length, &spec, scale) }
        })
        .context("read the app's buffer")?
        .context("the app's buffer does not fit in its memory pool")
    }

    /// # Safety
    /// `pool` must be valid for reads of `length` bytes. The app can change them at any time.
    #[expect(
        unsafe_code,
        reason = "a slice of the pool would promise that the app does not write to it"
    )]
    unsafe fn copy_pool(
        pool: *const u8,
        length: usize,
        spec: &BufferData,
        scale: i32,
    ) -> Option<Self> {
        let size = |value: i32| usize::try_from(value).ok();
        let (offset, stride) = (size(spec.offset)?, size(spec.stride)?);
        let scale = size(scale)?.max(1);
        let (columns, rows) = (size(spec.width)?, size(spec.height)?);
        let row_bytes = columns.checked_mul(4)?;
        let end = rows
            .checked_sub(1)?
            .checked_mul(stride)?
            .checked_add(offset)?
            .checked_add(row_bytes)?;
        if end > length {
            return None;
        }
        // The other advertised format, Argb8888, has an alpha channel.
        let opaque = if spec.format == wl_shm::Format::Xrgb8888 {
            0xff00_0000
        } else {
            0
        };
        let (width, height) = (columns / scale, rows / scale);
        let mut pixels = Vec::with_capacity(width * height);
        let mut row = vec![0_u32; columns];
        for y in 0..height {
            // SAFETY: the row ends at or before `end`, which is inside the pool, and `row` holds
            // `row_bytes` bytes of its own.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    pool.add(offset + y * scale * stride),
                    row.as_mut_ptr().cast::<u8>(),
                    row_bytes,
                );
            }
            pixels.extend(
                row.iter()
                    .step_by(scale)
                    .take(width)
                    .map(|pixel| u32::from_le(*pixel) | opaque),
            );
        }
        Some(Self {
            width,
            height,
            pixels,
        })
    }

    pub(crate) fn size(&self) -> Size<i32, Logical> {
        // A buffer's sides come from `i32`.
        (self.width as i32, self.height as i32).into()
    }

    /// Draw a window from its surfaces, from the lowest to the highest. `geometry` is the part
    /// that the app calls its window, which leaves out shadows.
    pub(crate) fn window(
        layers: &[(Point<i32, Logical>, &Picture)],
        geometry: Option<Rectangle<i32, Logical>>,
    ) -> Option<Self> {
        let sizes = layers.iter().map(|(place, layer)| (*place, layer.size()));
        let bounds = bounds(sizes, geometry)?;
        let (width, height) = (
            bounds.size.w.clamp(0, MAX_SIDE) as usize,
            bounds.size.h.clamp(0, MAX_SIDE) as usize,
        );
        let mut window = Self {
            width,
            height,
            pixels: vec![0; width * height],
        };
        for (place, layer) in layers {
            window.draw(layer, *place - bounds.loc);
        }
        Some(window)
    }

    /// Draw `layer` over this picture, and leave out what is outside it.
    fn draw(&mut self, layer: &Picture, place: Point<i32, Logical>) {
        // The first row or column of the layer to draw, where that lands, and how many follow.
        let visible = |place: i32, layer: usize, picture: usize| {
            let skipped = place.min(0).unsigned_abs() as usize;
            let start = place.max(0) as usize;
            let count = layer
                .saturating_sub(skipped)
                .min(picture.saturating_sub(start));
            (skipped, start, count)
        };
        let (from_x, to_x, columns) = visible(place.x, layer.width, self.width);
        let (from_y, to_y, rows) = visible(place.y, layer.height, self.height);
        if columns == 0 {
            return;
        }
        for row in 0..rows {
            let from = (from_y + row) * layer.width + from_x;
            let to = (to_y + row) * self.width + to_x;
            let below = &mut self.pixels[to..to + columns];
            for (below, above) in below.iter_mut().zip(&layer.pixels[from..from + columns]) {
                *below = over(*above, *below);
            }
        }
    }
}

/// The part of a window's surfaces that its picture shows.
pub(crate) fn bounds(
    layers: impl Iterator<Item = (Point<i32, Logical>, Size<i32, Logical>)>,
    geometry: Option<Rectangle<i32, Logical>>,
) -> Option<Rectangle<i32, Logical>> {
    let all = layers
        .map(|(place, size)| Rectangle::new(place, size))
        .reduce(|all, layer| all.merge(layer))?;
    match geometry {
        Some(geometry) => geometry.intersection(all),
        None => Some(all),
    }
}

/// One pixel over another, with colours that are already multiplied by their alpha.
fn over(above: u32, below: u32) -> u32 {
    let hidden = 255 - (above >> 24);
    match hidden {
        0 => above,
        _ => above
            .to_le_bytes()
            .into_iter()
            .zip(below.to_le_bytes())
            .rev()
            .fold(0, |pixel, (above, below)| {
                let channel = u32::from(above) + (u32::from(below) * hidden + 127) / 255;
                (pixel << 8) | channel.min(255)
            }),
    }
}

#[cfg(test)]
#[path = "unit/picture.rs"]
mod tests;
