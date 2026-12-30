use super::test_helpers::*;
use super::*;
use std::io::Cursor;

fn image() -> Image {
    Image {
        width: 2,
        height: 2,
        pixels: vec![
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ],
    }
}

#[test]
fn an_image_survives_a_round_trip() {
    assert_eq!(decode(&encode(&image()).unwrap()).unwrap(), image());
}

#[test]
fn encoding_is_byte_stable_for_one_image() {
    assert_eq!(encode(&image()).unwrap(), encode(&image()).unwrap());
}

#[test]
fn a_file_round_trip_preserves_the_pixels() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("nested").join("frame.png");
    write(&path, &image()).unwrap();
    assert_eq!(read(&path).unwrap(), image());
}

#[test]
fn a_non_png_file_is_reported_rather_than_panicking() {
    assert!(decode(b"not a png").is_err());
}

fn png_of(color: png::ColorType, depth: png::BitDepth, data: &[u8]) -> Vec<u8> {
    let mut encoded = Vec::new();
    let mut encoder = png::Encoder::new(&mut encoded, 2, 1);
    encoder.set_color(color);
    encoder.set_depth(depth);
    if color == png::ColorType::Indexed {
        encoder.set_palette(vec![1, 2, 3, 4, 5, 6]);
        encoder.set_trns(vec![255, 7]);
    }
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(data).unwrap();
    drop(writer);
    encoded
}

#[test]
fn a_picture_of_every_png_color_type_becomes_premultiplied_rgba() {
    use png::{BitDepth, ColorType};
    for (color, depth, data, pixels) in [
        (
            ColorType::Rgba,
            BitDepth::Eight,
            &[255, 128, 1, 128, 5, 6, 7, 0][..],
            [128, 64, 1, 128, 0, 0, 0, 0],
        ),
        (
            ColorType::Rgb,
            BitDepth::Eight,
            &[1, 2, 3, 4, 5, 6],
            [1, 2, 3, 255, 4, 5, 6, 255],
        ),
        (
            ColorType::Rgb,
            BitDepth::Sixteen,
            &[1, 0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 0],
            [1, 2, 3, 255, 4, 5, 6, 255],
        ),
        (
            ColorType::GrayscaleAlpha,
            BitDepth::Eight,
            &[9, 8, 7, 6],
            [0, 0, 0, 8, 0, 0, 0, 6],
        ),
        (
            ColorType::Grayscale,
            BitDepth::One,
            &[0b0100_0000],
            [0, 0, 0, 255, 255, 255, 255, 255],
        ),
        (
            ColorType::Indexed,
            BitDepth::Eight,
            &[1, 0],
            [0, 0, 0, 7, 1, 2, 3, 255],
        ),
    ] {
        let picture = decode_picture(Cursor::new(png_of(color, depth, data)), 2).unwrap();
        assert_eq!((picture.width, picture.height), (2, 1), "{color:?}");
        assert_eq!(picture.pixels, pixels, "{color:?} at {depth:?}");
    }
}

#[test]
fn a_picture_with_a_side_over_the_limit_is_refused() {
    let encoded = encode(&image()).unwrap();
    assert_eq!(decode_picture(Cursor::new(&encoded), 2).unwrap(), image());
    let error = decode_picture(Cursor::new(&encoded), 1)
        .unwrap_err()
        .to_string();
    assert!(error.contains("2x2 pixels are too many"), "{error}");
    for other in [&b"GIF89a"[..], b"\x89", b""] {
        let error = decode_picture(Cursor::new(other), 2)
            .unwrap_err()
            .to_string();
        assert!(error.contains("neither a PNG nor a JPEG"), "{error}");
    }
}
