//! Optional envelope inside RenderFrame.frame. Version zero cannot start a raw frame.
//! Keep the sequence at 6..14 for queue draining and update fences. The Zstandard
//! payload covers the entire original frame, including its sequence.
use crate::{consts::MAX_IPC_FRAME_LEN, errors::prelude::*};
use anyhow::ensure;
use zstd::{bulk, zstd_safe};

const PREFIX: usize = 14;
const TAG: [u8; 2] = [0, 1];
const MIN_RAW: usize = 117;
const SAVING: usize = 16;

/// Retain the original allocation so the writer charges the full decoded capacity.
/// Compression is optional, including when the encoder cannot fit the savings budget.
pub fn encode(frame: &mut Vec<u8>) {
    let raw = frame.len();
    if !(MIN_RAW..=MAX_IPC_FRAME_LEN).contains(&raw) {
        return;
    }
    // Zstandard needs working space beyond its final output, even at the savings boundary.
    let mut payload = Vec::with_capacity(zstd_safe::compress_bound(raw));
    let Ok(len) = bulk::Compressor::new(1).and_then(|mut encoder| {
        encoder.include_checksum(true)?;
        encoder.compress_to_buffer(frame, &mut payload)
    }) else {
        return;
    };
    if PREFIX + len + SAVING > raw {
        return;
    }
    frame.truncate(PREFIX);
    frame[..2].copy_from_slice(&TAG);
    frame[2..6].copy_from_slice(&(raw as u32).to_le_bytes());
    frame.extend_from_slice(&payload);
}

pub fn decode(frame: Vec<u8>, enabled: bool) -> Result<Vec<u8>> {
    if frame.first() != Some(&0) {
        return Ok(frame);
    }
    ensure!(enabled, "unnegotiated compressed render frame");
    ensure!(
        frame.starts_with(&TAG) && frame.len() >= PREFIX,
        "invalid compressed render header"
    );
    let raw = u32::from_le_bytes(frame[2..6].try_into().context("read render length")?) as usize;
    ensure!(
        (MIN_RAW..=MAX_IPC_FRAME_LEN).contains(&raw) && frame.len() <= raw - SAVING,
        "invalid decoded render length {raw}"
    );
    let payload = &frame[PREFIX..];
    // The frame header descriptor follows the four-byte magic. Require its content checksum.
    ensure!(
        payload.get(4).is_some_and(|flags| flags & 4 != 0)
            && zstd_safe::get_frame_content_size(payload).ok() == Some(Some(raw as u64))
            && zstd_safe::find_frame_compressed_size(payload) == Ok(payload.len()),
        "invalid Zstandard render frame"
    );
    let decoded = bulk::decompress(payload, raw).context("decompress render frame")?;
    ensure!(
        decoded.len() == raw && decoded[0] != 0 && decoded[6..14] == frame[6..14],
        "inconsistent compressed render frame"
    );
    Ok(decoded)
}
