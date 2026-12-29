use super::*;
use crate::render::image_io::decode_picture;
use std::io::Cursor;

/// 48x32 pixels: red and green over blue and white. The left column is 16 pixels wide.
const QUADRANTS: &[u8] = include_bytes!("fixtures/quadrants.jpg");
const PROGRESSIVE: &[u8] = include_bytes!("fixtures/quadrants-progressive.jpg");
const STORED_AS_RGB: &[u8] = include_bytes!("fixtures/quadrants-rgb.jpg");
const GRAY: &[u8] = include_bytes!("fixtures/quadrants-gray.jpg");

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const WHITE: [u8; 4] = [255, 255, 255, 255];

/// EXIF data with another entry before the orientation.
fn exif(orientation: u16, little: bool) -> Vec<u8> {
    let short = |value: u16| {
        if little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        }
    };
    let long = |value: u32| {
        if little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        }
    };
    let mut data = if little { b"II" } else { b"MM" }.to_vec();
    data.extend(short(42));
    data.extend(long(8));
    data.extend(short(2));
    for (tag, value) in [(0x0100, 7), (0x0112, orientation)] {
        data.extend(short(tag));
        data.extend(short(3));
        data.extend(long(1));
        data.extend(short(value));
        data.extend(short(0));
    }
    data.extend(long(0));
    data
}

/// The JPEG with `exif` in a segment of its own after the start marker.
fn with_exif(jpeg: &[u8], exif: &[u8]) -> Vec<u8> {
    let mut segment = vec![0xff, 0xe1];
    segment.extend((exif.len() as u16 + 8).to_be_bytes());
    segment.extend(b"Exif\0\0");
    segment.extend(exif);
    [&jpeg[..2], &segment, &jpeg[2..]].concat()
}

/// The colors in the four corners, a few pixels in: top left, top right, bottom left, bottom right.
fn corners(image: &Image) -> [[u8; 4]; 4] {
    let (right, bottom) = (image.width - 5, image.height - 5);
    [(4, 4), (right, 4), (4, bottom), (right, bottom)].map(|(x, y)| image.pixel(x, y))
}

fn assert_near(actual: [[u8; 4]; 4], expected: [[u8; 4]; 4], what: &str) {
    let near = actual
        .iter()
        .flatten()
        .zip(expected.iter().flatten())
        .all(|(actual, expected)| actual.abs_diff(*expected) <= 6);
    assert!(near, "{what}: {actual:?} instead of {expected:?}");
}

#[test]
fn a_jpeg_of_every_common_kind_becomes_rgba() {
    let gray = |level| [level, level, level, 255];
    for (name, encoded, colors) in [
        ("baseline", QUADRANTS, [RED, GREEN, BLUE, WHITE]),
        ("progressive", PROGRESSIVE, [RED, GREEN, BLUE, WHITE]),
        ("stored as RGB", STORED_AS_RGB, [RED, GREEN, BLUE, WHITE]),
        ("gray", GRAY, [gray(76), gray(150), gray(29), gray(255)]),
    ] {
        let image = decode_picture(Cursor::new(encoded), 48).unwrap();
        assert_eq!((image.width, image.height), (48, 32), "{name}");
        assert_near(corners(&image), colors, name);
    }
}

#[test]
fn a_photo_is_turned_the_way_its_camera_was_held() {
    for (value, size, colors) in [
        (1, (48, 32), [RED, GREEN, BLUE, WHITE]),
        (2, (48, 32), [GREEN, RED, WHITE, BLUE]),
        (3, (48, 32), [WHITE, BLUE, GREEN, RED]),
        (4, (48, 32), [BLUE, WHITE, RED, GREEN]),
        (5, (32, 48), [RED, BLUE, GREEN, WHITE]),
        (6, (32, 48), [BLUE, RED, WHITE, GREEN]),
        (7, (32, 48), [WHITE, GREEN, BLUE, RED]),
        (8, (32, 48), [GREEN, WHITE, RED, BLUE]),
        // Not an orientation.
        (0, (48, 32), [RED, GREEN, BLUE, WHITE]),
        (9, (48, 32), [RED, GREEN, BLUE, WHITE]),
    ] {
        for little in [true, false] {
            let encoded = with_exif(QUADRANTS, &exif(value, little));
            let image = decode_picture(Cursor::new(encoded), 48).unwrap();
            let what = format!("orientation {value}, little endian {little}");
            assert_eq!((image.width, image.height), size, "{what}");
            assert_near(corners(&image), colors, &what);
        }
    }
}

#[test]
fn damaged_exif_data_leaves_a_photo_as_it_is_stored() {
    let whole = exif(6, true);
    assert_eq!(orientation(&whole), Some(6));
    // The orientation's value ends 8 bytes before the end of the data.
    for length in 0..whole.len() - 6 {
        assert_eq!(orientation(&whole[..length]), None, "{length} bytes");
    }
    let mut elsewhere = whole;
    elsewhere[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(orientation(&elsewhere), None);
    let image = decode_picture(Cursor::new(with_exif(QUADRANTS, &elsewhere)), 48).unwrap();
    assert_eq!((image.width, image.height), (48, 32));
}

#[test]
fn a_jpeg_over_the_limit_or_without_pixels_is_refused() {
    let refused = |encoded: &[u8], most| {
        let error = decode_picture(Cursor::new(encoded), most).unwrap_err();
        format!("{error:#}")
    };
    let error = refused(QUADRANTS, 47);
    assert!(error.contains("48x32 pixels are too many"), "{error}");
    let error = refused(&QUADRANTS[..20], 48);
    assert!(error.contains("JPEG header"), "{error}");
}
