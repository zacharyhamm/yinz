#[cfg(any(test, target_os = "macos"))]
use std::io::BufWriter;

use anyhow::{anyhow, Context, Result};
use std::io::{BufRead, Seek};

mod jpeg;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

#[cfg(any(test, target_os = "macos"))]
pub fn encode(image: &Image) -> Result<Vec<u8>> {
    let mut encoded = Vec::new();
    {
        let writer = BufWriter::new(&mut encoded);
        let mut encoder = png::Encoder::new(writer, image.width, image.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Default);
        let mut writer = encoder
            .write_header()
            .context("failed to write PNG header")?;
        writer
            .write_image_data(&image.pixels)
            .context("failed to write PNG pixels")?;
    }
    Ok(encoded)
}

pub fn decode(encoded: &[u8]) -> Result<Image> {
    let decoder = png::Decoder::new(encoded);
    let mut reader = decoder.read_info().context("failed to read PNG header")?;
    let mut pixels = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut pixels)
        .context("failed to read PNG pixels")?;

    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return Err(anyhow::anyhow!(
            "expected 8-bit RGBA, found {:?} at {:?}",
            info.color_type,
            info.bit_depth
        ));
    }

    pixels.truncate(info.buffer_size());
    Ok(Image {
        width: info.width,
        height: info.height,
        pixels,
    })
}

/// Decode a PNG or JPEG file, which its first bytes tell apart, unless a side is longer than
/// `most` pixels. Background textures use premultiplied RGBA.
pub fn decode_picture(mut encoded: impl BufRead + Seek, most: u32) -> Result<Image> {
    let start = encoded.fill_buf().context("failed to read the file")?;
    if start.starts_with(b"\x89PNG") {
        decode_png(encoded, most)
    } else if start.starts_with(b"\xff\xd8") {
        jpeg::decode(encoded, most)
    } else {
        Err(anyhow!("it is neither a PNG nor a JPEG image"))
    }
}

/// Before the pixels are allocated.
fn check_size(width: u32, height: u32, most: u32) -> Result<()> {
    if width > most || height > most {
        return Err(anyhow!(
            "{width}x{height} pixels are too many, at most {most}x{most} are supported"
        ));
    }
    Ok(())
}

/// Decode a PNG of any color type and depth.
fn decode_png(encoded: impl BufRead, most: u32) -> Result<Image> {
    let mut decoder = png::Decoder::new(encoded);
    decoder.set_transformations(png::Transformations::ALPHA | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().context("failed to read PNG header")?;
    check_size(reader.info().width, reader.info().height, most)?;
    let mut decoded = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut decoded)
        .context("failed to read PNG pixels")?;
    decoded.truncate(info.buffer_size());
    let rgba = |channels: usize, of: fn(&[u8]) -> [u8; 4]| {
        decoded.chunks_exact(channels).flat_map(of).collect()
    };
    let mut pixels = match info.color_type {
        png::ColorType::Rgba => decoded,
        png::ColorType::Rgb => rgba(3, |rgb| [rgb[0], rgb[1], rgb[2], 255]),
        png::ColorType::GrayscaleAlpha => rgba(2, |gray| [gray[0], gray[0], gray[0], gray[1]]),
        png::ColorType::Grayscale => rgba(1, |gray| [gray[0], gray[0], gray[0], 255]),
        png::ColorType::Indexed => {
            return Err(anyhow!("the PNG palette was not expanded"));
        },
    };
    // Filter and generate mipmaps without mixing in colors hidden by transparency.
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel[..3] {
            *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
        }
    }
    Ok(Image {
        width: info.width,
        height: info.height,
        pixels,
    })
}

#[cfg(test)]
pub(crate) mod test_helpers;

#[cfg(test)]
#[path = "unit/image_io_tests.rs"]
mod tests;
