//! JPEG pictures, turned the way their camera was held.

use super::{check_size, Image};
use anyhow::{anyhow, Context, Result};
use std::io::{BufRead, Seek};
use zune_jpeg::zune_core::{colorspace::ColorSpace, options::DecoderOptions};
use zune_jpeg::JpegDecoder;

pub(super) fn decode(encoded: impl BufRead + Seek, most: u32) -> Result<Image> {
    let sides = |most: usize| {
        DecoderOptions::default()
            // The decoder makes RGB of every kind of JPEG, but not RGBA of one that stores RGB.
            .jpeg_set_out_colorspace(ColorSpace::RGB)
            .set_max_width(most)
            .set_max_height(most)
    };
    // Any size at first, so that one over the limit is reported as such.
    let mut decoder = JpegDecoder::new_with_options(encoded, sides(usize::from(u16::MAX)));
    decoder
        .decode_headers()
        .context("failed to read JPEG header")?;
    let info = decoder.info().context("missing JPEG header")?;
    check_size(info.width.into(), info.height.into(), most)?;
    // A header can leave the height to the pixels, which then stay within the limit too.
    decoder.set_options(sides(most as usize));
    let rgb = decoder.decode().context("failed to read JPEG pixels")?;
    let info = decoder.info().context("missing JPEG header")?;
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    if rgb.len() != width as usize * height as usize * 3 {
        return Err(anyhow!("the JPEG has a different number of pixels"));
    }
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
    for &[red, green, blue] in rgb.as_chunks::<3>().0 {
        pixels.extend_from_slice(&[red, green, blue, 255]);
    }
    let image = Image {
        width,
        height,
        pixels,
    };
    let turn = info.exif_data.as_deref().and_then(orientation);
    Ok(oriented(image, turn.unwrap_or(1)))
}

/// The orientation in EXIF data, from 1 (as stored) to 8. `None` if it has none that is usable.
fn orientation(exif: &[u8]) -> Option<u16> {
    const ORIENTATION: u16 = 0x0112;
    const ENTRY: usize = 12;
    let little = match exif.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let short = |at: usize| {
        let bytes = exif.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    };
    let directory = exif.get(4..8)?.try_into().ok()?;
    let directory = if little {
        u32::from_le_bytes(directory)
    } else {
        u32::from_be_bytes(directory)
    } as usize;
    let entries = usize::from(short(directory)?);
    (0..entries)
        .map_while(|entry| {
            let at = directory.checked_add(2 + entry * ENTRY)?;
            Some((short(at)?, short(at.checked_add(8)?)?))
        })
        .find(|(tag, _)| *tag == ORIENTATION)
        .map(|(_, value)| value)
        .filter(|value| (1..=8).contains(value))
}

/// The picture as `orientation` says it is to be seen.
fn oriented(image: Image, orientation: u16) -> Image {
    if orientation == 1 {
        return image;
    }
    let (right, bottom) = (image.width - 1, image.height - 1);
    let (width, height) = if orientation < 5 {
        (image.width, image.height)
    } else {
        (image.height, image.width)
    };
    let mut pixels = Vec::with_capacity(image.pixels.len());
    for y in 0..height {
        for x in 0..width {
            let (from_x, from_y) = match orientation {
                2 => (right - x, y),
                3 => (right - x, bottom - y),
                4 => (x, bottom - y),
                5 => (y, x),
                6 => (y, bottom - x),
                7 => (right - y, bottom - x),
                _ => (right - y, x),
            };
            let at = (from_y as usize * image.width as usize + from_x as usize) * 4;
            pixels.extend_from_slice(&image.pixels[at..at + 4]);
        }
    }
    Image {
        width,
        height,
        pixels,
    }
}

#[cfg(test)]
#[path = "../unit/jpeg_tests.rs"]
mod tests;
