//! From the pixels of a grid with cells of its own size to those of the frame that draws it.
use yinz_core::pane_size::SizeInPixels;

/// A pane's text can be smaller or larger than normal. Its grid places images in cells of that
/// size, but a pane with an image is drawn on the frame, in normal cells. Every measure of an
/// image is scaled so that it covers as many cells there. Whole cells map to whole cells.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FrameScale {
    grid: SizeInPixels,
    frame: SizeInPixels,
}

impl FrameScale {
    /// `None` if both have the same cells, or one is unknown, and pixels are drawn as they are.
    pub(crate) fn new(grid: Option<SizeInPixels>, frame: Option<SizeInPixels>) -> Option<Self> {
        let (grid, frame) = (grid?, frame?);
        let measured = [grid, frame]
            .iter()
            .all(|cell| cell.width > 0 && cell.height > 0);
        (measured && grid != frame).then_some(Self { grid, frame })
    }
    /// The size a whole image is drawn at.
    pub(crate) fn size(self, (width, height): (usize, usize)) -> (usize, usize) {
        (
            scaled(width, self.grid.width, self.frame.width).max(1),
            scaled(height, self.grid.height, self.frame.height).max(1),
        )
    }
    /// The start and length of a part of an image. `None` if nothing of it is left. The edges are
    /// scaled and not the length, so parts that touch still do.
    pub(crate) fn columns(self, start: usize, len: usize) -> Option<(usize, usize)> {
        part(start, len, self.grid.width, self.frame.width)
    }
    pub(crate) fn rows(self, start: usize, len: usize) -> Option<(usize, usize)> {
        part(start, len, self.grid.height, self.frame.height)
    }
    /// An offset from the corner of a cell, which stays inside the cell.
    pub(crate) fn cell_offset(self, (x, y): (u32, u32)) -> (u32, u32) {
        let axis = |offset: u32, grid, frame| (offset as usize * frame / grid) as u32;
        (
            axis(x, self.grid.width, self.frame.width),
            axis(y, self.grid.height, self.frame.height),
        )
    }
}

fn scaled(pixels: usize, grid: usize, frame: usize) -> usize {
    pixels.saturating_mul(frame).saturating_add(grid / 2) / grid
}

fn part(start: usize, len: usize, grid: usize, frame: usize) -> Option<(usize, usize)> {
    let (first, end) = (
        scaled(start, grid, frame),
        scaled(start.saturating_add(len), grid, frame),
    );
    // The first pixel of an image stays, as in its whole size.
    let end = if first == 0 { end.max(1) } else { end };
    (len > 0 && end > first).then_some((first, end - first))
}

#[cfg(test)]
#[path = "./unit/frame_scale_tests.rs"]
mod frame_scale_tests;
