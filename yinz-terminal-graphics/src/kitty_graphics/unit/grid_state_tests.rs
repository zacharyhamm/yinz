use super::{crop_rgba, scale_rgba, KittyGrid, KittyPlacement, KittyVerticalAnchor};
use crate::kitty_graphics::store::KittyImageStore;
use crate::sixel::PixelRect;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use yinz_core::pane_size::SizeInPixels;

fn rgba_pixel(value: u8) -> [u8; 4] {
    [value, value, value, 255]
}

fn raster(values: &[u8]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| rgba_pixel(*value).to_vec())
        .collect()
}

fn test_grid() -> KittyGrid {
    KittyGrid::new(
        Rc::new(RefCell::new(Some(SizeInPixels {
            width: 10,
            height: 20,
        }))),
        Rc::new(RefCell::new(KittyImageStore::default())),
    )
}

fn test_placement(y: isize, height: usize) -> KittyPlacement {
    KittyPlacement {
        image_id: 1,
        placement_id: 0,
        placement_uid: 0,
        internal_id: 1,
        position_cell_size: SizeInPixels {
            width: 10,
            height: 20,
        },
        display_rect: PixelRect {
            x: 0,
            y,
            width: 20,
            height,
        },
        source_rect: PixelRect {
            x: 0,
            y: 0,
            width: 20,
            height,
        },
        emit_x: 0,
        emit_y: 0,
        scaled_px: None,
        dest_cells: (2, 2),
        variant_key: crate::kitty_graphics::store::ScaledImageKey {
            source: crate::sixel::PixelRect::new(0, 0, 40, 20),
            size: (20, 40),
        },
        cell_offset: (0, 0),
        placed_offset: Default::default(),
        z_index: 0,
        vertical_anchor: KittyVerticalAnchor {
            canonical_line: 0,
            offset_px_from_line_start: 0,
        },
        is_placeholder: false,
        relative_to: None,
    }
}

#[test]
fn scale_rgba_identity() {
    let src = raster(&[10, 20, 30, 40]);
    let out = scale_rgba(&src, 2, 2, 2, 2);
    assert_eq!(out, src);
}

#[test]
fn scale_rgba_upscales_constant_pixel() {
    let src = raster(&[123]);
    let out = scale_rgba(&src, 1, 1, 3, 3);
    assert_eq!(out, raster(&[123; 9]));
}

#[test]
fn scale_rgba_bilinear_gradient() {
    let src = raster(&[0, 255]);
    let out = scale_rgba(&src, 2, 1, 4, 1);
    let expected: Vec<u8> = vec![
        0, 0, 0, 255, 64, 64, 64, 255, 191, 191, 191, 255, 255, 255, 255, 255,
    ];
    assert_eq!(out, expected);
}

#[test]
fn scale_rgba_matches_direct_bilinear_sampling() {
    // Compare every channel, including alpha, through row reuse, skipped source
    // rows, fractional edges and the boundary between horizontal blocks.
    for (w, h, dw, dh) in [
        (1, 7, 9, 2),
        (6, 1, 2, 10),
        (7, 5, 11, 13),
        (11, 17, 3, 5),
        (26, 9, 1025, 14),
        (1041, 8, 513, 3),
        (17, 27, 1025, 1025), // can span worker bands
    ] {
        let src: Vec<_> = (0..w * h * 4).map(|i| (i * 71 + i / 3) as u8).collect();
        let out = scale_rgba(&src, w, h, dw, dh);
        assert_eq!(out.len(), dw * dh * 4);
        for y in 0..dh {
            let fy = ((y as f64 + 0.5) * h as f64 / dh as f64 - 0.5).max(0.0);
            let y0 = fy.floor() as usize;
            let y1 = (y0 + 1).min(h - 1);
            for x in 0..dw {
                let fx = ((x as f64 + 0.5) * w as f64 / dw as f64 - 0.5).max(0.0);
                let x0 = fx.floor() as usize;
                let x1 = (x0 + 1).min(w - 1);
                for c in 0..4 {
                    let at = |x: usize, y: usize| src[(y * w + x) * 4 + c] as f64;
                    let blend = |a, b, t: f64| (1.0 - t) * a + t * b;
                    let a = blend(at(x0, y0), at(x1, y0), fx.fract());
                    let b = blend(at(x0, y1), at(x1, y1), fx.fract());
                    let expected = blend(a, b, fy.fract()).round() as u8;
                    assert_eq!(out[(y * dw + x) * 4 + c], expected, "({x},{y}) channel {c}");
                }
            }
        }
    }
}

#[test]
fn crop_rgba_extracts_sub_rect() {
    let src = raster(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
    let out = crop_rgba(&src, 4, 4, 1, 1, 2, 2);
    assert_eq!(out, raster(&[5, 6, 9, 10]));
}

#[test]
fn changed_chunks_for_placement_straddling_changed_rect() {
    let mut grid = test_grid();
    grid.placements.push_back(test_placement(30, 40));
    let mut changed_rects = HashMap::new();
    changed_rects.insert(1, 1);
    let chunks = grid.changed_kitty_chunks_in_viewport(changed_rects, 0, 4, 0, 0);
    assert_eq!(chunks.len(), 1);
    let chunk = &chunks[0];
    assert_eq!(chunk.cell_x, 0);
    assert_eq!(chunk.cell_y, 1);
    assert_eq!(chunk.source_px_x, 0);
    assert_eq!(chunk.source_px_y, 0);
    assert_eq!(chunk.source_px_width, 20);
    assert_eq!(chunk.source_px_height, 10);
    assert_eq!(chunk.scaled_px, None);
}

#[test]
fn clear_visible_placements_keeps_history_resident_images() {
    let mut grid = test_grid();
    grid.placements.push_back(test_placement(0, 40));
    grid.placements.push_back(test_placement(400, 40));
    grid.clear_visible_placements(20);
    assert_eq!(grid.placement_count(), 1);
    assert_eq!(grid.placements[0].display_rect.y, 0);
}

#[test]
fn clear_all_placements_removes_history_resident_images() {
    let mut grid = test_grid();
    grid.placements.push_back(test_placement(0, 40));
    grid.placements.push_back(test_placement(400, 40));
    grid.clear_all_placements();
    assert_eq!(grid.placement_count(), 0);
}

#[test]
fn changed_chunks_for_placement_with_top_scrolled_above_viewport() {
    let mut grid = test_grid();
    grid.placements.push_back(test_placement(-20, 60));
    let chunks = grid.viewport_kitty_chunks(3, 0, 4, 0, 0);
    assert_eq!(chunks.len(), 1);
    let chunk = &chunks[0];
    assert_eq!(chunk.cell_x, 0);
    assert_eq!(chunk.cell_y, 0);
    assert_eq!(chunk.source_px_x, 0);
    assert_eq!(chunk.source_px_y, 20);
    assert_eq!(chunk.source_px_width, 20);
    assert_eq!(chunk.source_px_height, 40);
}

#[test]
fn changed_chunks_shift_cell_coordinates_by_viewport_offsets() {
    let mut grid = test_grid();
    let cell_width = 10usize;
    let cell_height = 20usize;
    let placement_x = 0usize;
    let placement_y = 30usize;
    grid.placements
        .push_back(test_placement(placement_y as isize, 40));
    let mut changed_rects = HashMap::new();
    changed_rects.insert(1, 1);
    let viewport_x_offset = 5usize;
    let viewport_y_offset = 7usize;
    let chunks = grid.changed_kitty_chunks_in_viewport(
        changed_rects,
        0,
        4,
        viewport_x_offset,
        viewport_y_offset,
    );
    assert_eq!(chunks.len(), 1);
    let chunk = &chunks[0];
    let expected_cell_x = viewport_x_offset + placement_x / cell_width;
    let expected_cell_y = viewport_y_offset + placement_y / cell_height;
    assert_eq!(chunk.cell_x, expected_cell_x);
    assert_eq!(chunk.cell_y, expected_cell_y);
    assert_eq!(chunk.source_px_x, 0);
    assert_eq!(chunk.source_px_y, 0);
    assert_eq!(chunk.source_px_width, 20);
    assert_eq!(chunk.source_px_height, 10);
}

#[test]
fn changed_chunks_for_scaled_placement_use_variant_space() {
    let mut grid = test_grid();
    let mut placement = test_placement(0, 40);
    placement.scaled_px = Some((20, 40));
    placement.dest_cells = (2, 2);
    grid.placements.push_back(placement);
    let mut changed_rects = HashMap::new();
    changed_rects.insert(1, 1);
    let chunks = grid.changed_kitty_chunks_in_viewport(changed_rects, 0, 4, 0, 0);
    assert_eq!(chunks.len(), 1);
    let chunk = &chunks[0];
    assert_eq!(chunk.cell_y, 1);
    assert_eq!(chunk.source_px_y, 20);
    assert_eq!(chunk.source_px_height, 20);
    assert_eq!(chunk.scaled_px, Some((20, 40)));
    assert_eq!(chunk.dest_cells, (2, 2));
}

#[test]
fn changed_chunks_propagate_emit_offsets_of_clipped_placement() {
    let mut grid = test_grid();
    let mut placement = test_placement(100, 20);
    placement.emit_y = 20;
    grid.placements.push_back(placement);
    let mut changed_rects = HashMap::new();
    changed_rects.insert(5, 1);
    let chunks = grid.changed_kitty_chunks_in_viewport(changed_rects, 0, 4, 0, 0);
    assert_eq!(chunks.len(), 1);
    let chunk = &chunks[0];
    assert_eq!(chunk.cell_y, 5);
    assert_eq!(chunk.source_px_y, 20);
    assert_eq!(chunk.source_px_height, 20);
}

#[test]
fn region_scroll_alt_full_screen_moves_and_clips_at_top() {
    let mut grid = test_grid();
    grid.placements.push_back(test_placement(40, 40));
    grid.placements.push_back(test_placement(0, 40));
    grid.placements.push_back(test_placement(180, 20));
    grid.apply_region_scroll(0, 200, 20, 0, 0, false);
    assert_eq!(grid.placements.len(), 3);
    assert_eq!(grid.placements[0].display_rect.y, 20);
    assert_eq!(grid.placements[0].display_rect.height, 40);
    assert_eq!(grid.placements[0].emit_y, 0);
    assert_eq!(grid.placements[1].display_rect.y, 0);
    assert_eq!(grid.placements[1].display_rect.height, 20);
    assert_eq!(grid.placements[1].emit_y, 20);
    assert_eq!(grid.placements[2].display_rect.y, 160);
}

#[test]
fn region_scroll_top_zero_non_alt_keeps_inside_and_shifts_below() {
    let mut grid = test_grid();
    grid.placements.push_back(test_placement(0, 20));
    grid.placements.push_back(test_placement(60, 40));
    grid.placements.push_back(test_placement(160, 20));
    grid.apply_region_scroll(40, 140, 20, 20, 40, false);
    assert_eq!(grid.placements.len(), 3);
    assert_eq!(grid.placements[0].display_rect.y, 0);
    assert_eq!(grid.placements[1].display_rect.y, 60);
    assert_eq!(grid.placements[1].display_rect.height, 40);
    assert_eq!(grid.placements[2].display_rect.y, 180);
}

#[test]
fn region_scroll_inner_region_moves_inside_and_clips_straddler() {
    let mut grid = test_grid();
    grid.placements.push_back(test_placement(40, 20));
    grid.placements.push_back(test_placement(80, 40));
    grid.placements.push_back(test_placement(0, 20));
    grid.apply_region_scroll(20, 100, 20, 0, 0, false);
    assert_eq!(grid.placements.len(), 3);
    assert_eq!(grid.placements[0].display_rect.y, 20);
    assert_eq!(grid.placements[0].display_rect.height, 20);
    assert_eq!(grid.placements[1].display_rect.y, 100);
    assert_eq!(grid.placements[1].display_rect.height, 20);
    assert_eq!(grid.placements[1].emit_y, 20);
    assert_eq!(grid.placements[2].display_rect.y, 0);
}

#[test]
fn region_scroll_reaps_placement_scrolled_out_of_region() {
    let mut grid = test_grid();
    grid.placements.push_back(test_placement(20, 20));
    grid.apply_region_scroll(20, 100, 20, 0, 0, false);
    assert_eq!(grid.placements.len(), 0);
}

#[test]
fn reverse_index_region_scroll_clips_bottom_of_straddler() {
    let mut grid = test_grid();
    grid.placements.push_back(test_placement(40, 40));
    grid.apply_region_scroll(0, 80, -20, 0, 0, false);
    assert_eq!(grid.placements.len(), 1);
    let placement = &grid.placements[0];
    assert_eq!(placement.display_rect.y, 60);
    assert_eq!(placement.display_rect.height, 20);
    assert_eq!(placement.emit_y, 0);
    assert_eq!(placement.source_rect.y, 0);
}

#[test]
fn reverse_index_region_scroll_reaps_fully_below_margin() {
    let mut grid = test_grid();
    grid.placements.push_back(test_placement(60, 20));
    grid.apply_region_scroll(0, 80, -20, 0, 0, false);
    assert_eq!(grid.placements.len(), 0);
}

// ---- property-based tests (hegel) ----

use hegel::generators;

/// `crop_rgba` takes seven unrelated `usize`s and indexes `src` with the product of three of
/// them. Sizes are capped only to keep allocation sane, not to dodge edge cases: 0 and 1 are
/// generated, and `x`/`y`/`w`/`h` are free to point outside the buffer.
#[hegel::test]
fn crop_rgba_never_panics(tc: hegel::TestCase) {
    let src: Vec<u8> = tc.draw(generators::binary().max_size(4096));
    let src_w = tc.draw(generators::integers::<usize>().max_value(64));
    let src_h = tc.draw(generators::integers::<usize>().max_value(64));
    let x = tc.draw(generators::integers::<usize>().max_value(64));
    let y = tc.draw(generators::integers::<usize>().max_value(64));
    let w = tc.draw(generators::integers::<usize>().max_value(64));
    let h = tc.draw(generators::integers::<usize>().max_value(64));
    let out = crop_rgba(&src, src_w, src_h, x, y, w, h);
    assert!(
        out.len().is_multiple_of(4),
        "crop_rgba(src.len()={}, src_w={}, src_h={}, x={}, y={}, w={}, h={}) returned {} bytes, \
         not a whole number of rgba pixels",
        src.len(),
        src_w,
        src_h,
        x,
        y,
        w,
        h,
        out.len()
    );
}

#[hegel::test]
fn crop_rgba_of_an_in_bounds_rect_is_exactly_w_times_h_pixels(tc: hegel::TestCase) {
    let src_w = tc.draw(generators::integers::<usize>().max_value(32));
    let src_h = tc.draw(generators::integers::<usize>().max_value(32));
    let x = tc.draw(generators::integers::<usize>().max_value(src_w));
    let y = tc.draw(generators::integers::<usize>().max_value(src_h));
    let w = tc.draw(generators::integers::<usize>().max_value(src_w - x));
    let h = tc.draw(generators::integers::<usize>().max_value(src_h - y));
    let src = vec![7u8; src_w * src_h * 4];
    let out = crop_rgba(&src, src_w, src_h, x, y, w, h);
    assert_eq!(
        out.len(),
        w * h * 4,
        "crop_rgba(src_w={}, src_h={}, x={}, y={}, w={}, h={}) returned {} bytes, expected {}",
        src_w,
        src_h,
        x,
        y,
        w,
        h,
        out.len(),
        w * h * 4
    );
}

#[test]
fn unscaled_crop_origin_is_added_to_clipped_output() {
    // Spec: "`x, y, w, h` [...] specify the top-left corner, width and height of the
    // source rectangle", in pixels.
    let mut grid = test_grid();
    let mut placement = test_placement(0, 40);
    placement.source_rect.x = 7;
    placement.source_rect.y = 9;
    placement.emit_x = 2;
    placement.emit_y = 3;
    grid.placements.push_back(placement);
    for (row, expected_y) in [(0, 12), (1, 32)] {
        let chunks = grid.changed_kitty_chunks_in_viewport(HashMap::from([(row, 1)]), 0, 4, 0, 0);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].source_px_x, 9);
        assert_eq!(chunks[0].source_px_y, expected_y);
        assert_eq!(chunks[0].source_px_height, 20);
    }
    grid.placements[0].scaled_px = Some((20, 40));
    let chunks = grid.changed_kitty_chunks_in_viewport(HashMap::from([(1, 1)]), 0, 4, 0, 0);
    assert_eq!((chunks[0].source_px_x, chunks[0].source_px_y), (2, 23));
}
