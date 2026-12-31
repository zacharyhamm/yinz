use super::*;
use crate::render::scene::CellRect;

const COLS: usize = 64;
const ROWS: usize = 20;
const TEXT: TextSpan = TextSpan { top: 3, height: 11 };

fn metrics(width: u32, height: u32) -> CellMetrics {
    CellMetrics {
        width,
        height,
        baseline: height * 3 / 4,
        underline_top: height * 3 / 4 + 1,
        strikeout_top: height / 2,
        stroke: 1,
    }
}

/// A band whose rows start at its top, for cells of 20 pixels.
fn band(height: u32, rows: u32, pitch: u32) -> Band {
    Band {
        origin: (5, ((height - rows * pitch) / 2) as i32),
        height,
        rows,
        cell: 20,
        pitch,
        crop: (20 - pitch) / 2,
    }
}

/// A bar over the top `height` rows of a grid of 10 by 20 pixel cells, with cells of 8 by 16.
fn place(height: usize, band: Option<Band>, covers: Vec<CellRect>, extend: bool) -> BarRows {
    let held = HeldOut {
        content: CellRect {
            x: 0,
            y: 0,
            cols: COLS,
            rows: height,
        },
        covers,
    };
    BarPlace {
        held: &held,
        rows: height * 20 / 16,
        own: metrics(8, 16),
        text: TEXT,
        frame: FrameGrid {
            normal: metrics(10, 20),
            grid: TermSize {
                cols: COLS,
                rows: ROWS,
            },
            window_width: 650,
            origin: (
                5,
                band.map_or(7, |band| band.height as i32 - band.rows as i32 * 20),
            ),
            band,
            margins: if extend {
                Margins {
                    left: 5,
                    top: 7,
                    right: 5,
                    bottom: 13,
                }
            } else {
                Margins::default()
            },
            bottom_extra: 0,
        },
    }
    .rows()
}

/// The first pixel, pitch and crop of each part, with its rows.
fn slots(bar: &BarRows) -> Vec<(Range<usize>, i32, u32, u32)> {
    bar.parts
        .iter()
        .map(|part| (part.rows.clone(), part.first, part.pitch, part.crop))
        .collect()
}

fn region(left: i32, top: i32, right: i32, bottom: i32) -> PixelRect {
    PixelRect {
        left,
        top,
        right,
        bottom,
    }
}

#[test]
fn bar_rows_are_centred_in_the_height_of_the_frames_rows() {
    let one = place(1, None, vec![], false);
    assert_eq!((one.left, one.cell), (5, 16));
    assert_eq!(slots(&one), [(0..1, 7 + 2, 16, 0)]);
    assert_eq!(one.parts[0].regions, [region(5, 7, 645, 27)]);
    assert_eq!(
        slots(&place(2, None, vec![], false)),
        [(0..1, 9, 16, 0), (1..2, 29, 16, 0)]
    );
    // Padding that continues the bar's colours belongs to it.
    let extended = place(1, None, vec![], true);
    assert_eq!(slots(&extended), slots(&one));
    assert_eq!(extended.parts[0].regions, [region(0, 0, 650, 27)]);
}

#[test]
fn bar_rows_beside_a_notch_are_spaced_by_their_own_height() {
    // Whole rows, centred in the band.
    let whole = place(2, Some(band(44, 2, 20)), vec![], false);
    assert_eq!(slots(&whole), [(0..2, 6, 16, 0)]);
    assert_eq!(whole.parts[0].regions, [region(0, 0, 650, 44)]);
    // Rows that must move together keep every pixel of their letters.
    let tight = place(3, Some(band(44, 3, 14)), vec![], false);
    let [(rows, first, pitch, crop)] = &slots(&tight)[..] else {
        panic!("{tight:?}");
    };
    assert_eq!((rows.clone(), *first, *pitch), (0..3, 1, 14));
    assert!(*crop <= TEXT.top && crop + pitch >= TEXT.top + TEXT.height);
    // Tab groups in a band of one row: no row crosses its edge.
    let split = place(2, Some(band(30, 1, 20)), vec![], false);
    assert_eq!(slots(&split), [(0..1, 7, 16, 0), (1..2, 30 + 2, 16, 0)]);
    assert_eq!(split.parts[0].regions, [region(0, 0, 650, 30)]);
    assert_eq!(split.parts[1].regions, [region(5, 30, 645, 50)]);
    // Before the session makes the bar as high as the band, it has the band's first row.
    let early = place(1, Some(band(44, 2, 20)), vec![], false);
    assert_eq!(slots(&early), [(0..1, 4, 16, 0)]);
    assert_eq!(early.parts[0].regions, [region(0, 0, 650, 22)]);
    // It places every row even when they do not divide at the band's edge.
    let uneven = place(4, Some(band(44, 2, 20)), vec![], false);
    assert_eq!(
        uneven
            .parts
            .iter()
            .map(|part| part.rows.len())
            .sum::<usize>(),
        5
    );
}

#[test]
fn bar_rows_leave_popups_uncovered() {
    let popup = CellRect {
        x: 10,
        y: 1,
        cols: 5,
        rows: 4,
    };
    let bar = place(2, Some(band(44, 2, 20)), vec![popup], false);
    let covered = |x: i32, y: i32| {
        bar.parts[0].regions.iter().any(|region| {
            (region.left..region.right).contains(&x) && (region.top..region.bottom).contains(&y)
        })
    };
    assert!(covered(5 + 100, 21));
    assert!(!covered(5 + 100, 22) && !covered(5 + 149, 43));
    assert!(covered(5 + 99, 43) && covered(5 + 150, 43));
}

/// Every pixel of the bar's height is on the row drawn there, or on the nearest one.
#[test]
fn bar_rows_pointer_finds_the_row_drawn_there() {
    for (height, band) in [
        (1, None),
        (2, None),
        (2, Some(band(44, 2, 20))),
        (3, Some(band(44, 3, 14))),
        (2, Some(band(30, 1, 20))),
    ] {
        let bar = place(height, band, vec![], false);
        for part in &bar.parts {
            for y in part.span.clone() {
                let pixel = bar.pixel(f64::from(y) + 0.5, part.base.start).unwrap();
                let slot = (y - part.first).div_euclid(part.pitch as i32);
                let last = part.rows.len() as i32 - 1;
                let row = part.rows.start + slot.clamp(0, last) as usize;
                assert_eq!((pixel / 16.0) as usize, row, "{height} {band:?} {y}");
                if (0..=last).contains(&slot) {
                    let drawn = part.first + slot * part.pitch as i32 - part.crop as i32;
                    let within = (pixel - (row * 16) as f64) as i32;
                    assert_eq!(drawn + within, y, "{height} {band:?} {y}");
                }
            }
        }
        assert_eq!(bar.pixel(0.0, height), None);
    }
}

#[test]
fn bar_rows_take_their_pixels_out_of_the_frames_fill() {
    let bar = place(1, None, vec![], true);
    let color = [1, 2, 3];
    let mut rects = vec![Rect {
        x: -5,
        y: -7,
        width: 650,
        height: 100,
        color,
    }];
    bar.cut_out_of(&mut rects, (5, 7));
    assert_eq!(
        rects,
        [Rect {
            x: -5,
            y: 20,
            width: 650,
            height: 73,
            color,
        }]
    );
}
