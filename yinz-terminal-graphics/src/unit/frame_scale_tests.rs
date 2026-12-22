use super::*;
use hegel::generators;

const fn cell(width: usize, height: usize) -> SizeInPixels {
    SizeInPixels { width, height }
}

#[test]
fn equal_and_unknown_cells_need_no_scale() {
    let normal = Some(cell(8, 16));
    assert!(FrameScale::new(normal, normal).is_none());
    assert!(FrameScale::new(None, normal).is_none());
    assert!(FrameScale::new(normal, None).is_none());
    assert!(FrameScale::new(normal, Some(cell(0, 16))).is_none());
    assert!(FrameScale::new(normal, Some(cell(8, 17))).is_some());
}

/// Cut an image at every cell: the parts lie on the frame's cells, one after the other, and are
/// all of the image.
#[hegel::test]
fn parts_cut_at_cells_meet_on_the_frames_cells(tc: hegel::TestCase) {
    let size = generators::integers::<usize>().min_value(1).max_value(60);
    let (grid, frame) = (tc.draw(&size), tc.draw(&size));
    let len = tc.draw(generators::integers::<usize>().min_value(1).max_value(500));
    let Some(scale) = FrameScale::new(Some(cell(grid, 1)), Some(cell(frame, 1))) else {
        return;
    };
    let (whole, _) = scale.size((len, 1));
    let mut next = 0;
    for (index, start) in (0..len).step_by(grid).enumerate() {
        let Some((first, drawn)) = scale.columns(start, grid.min(len - start)) else {
            // Only a remainder of less than half a pixel is left out.
            assert!(start + grid >= len);
            continue;
        };
        assert_eq!(first, index * frame);
        assert_eq!(first, next);
        assert!(drawn <= frame);
        next = first + drawn;
    }
    assert_eq!(next, whole);
    for offset in 0..grid as u32 {
        assert!((scale.cell_offset((offset, 0)).0 as usize) < frame);
    }
}
