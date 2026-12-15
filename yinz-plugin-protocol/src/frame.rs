//! A four-byte big-endian payload length followed by that many bytes.
//!
//! The caller selects an inclusive payload limit. The header is separate from
//! that budget. Use [`FrameCodec::decode_header`] to size an incremental
//! receive buffer, or the blocking methods to read and write whole frames.

use serde::{de::DeserializeOwned, Serialize};
use std::{
    collections::TryReserveError,
    error::Error,
    fmt,
    io::{self, Read, Write},
};

pub const HEADER_LEN: usize = 4;

/// Validated sizes of a single frame, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameSize {
    payload_len: usize,
    frame_len: usize,
    wire_len: u32,
}

impl FrameSize {
    pub(crate) const fn header(self) -> [u8; HEADER_LEN] {
        self.wire_len.to_be_bytes()
    }

    pub const fn payload_len(self) -> usize {
        self.payload_len
    }

    pub const fn frame_len(self) -> usize {
        self.frame_len
    }
}

/// The failed operation and its original cause, when available.
#[derive(Debug)]
pub enum FrameError {
    PayloadTooLarge { max_payload_len: usize },
    UnrepresentableLength,
    ReadHeader(io::Error),
    ReadReserve(TryReserveError),
    ReadBody(io::Error),
    Decode(serde_json::Error),
    EncodeReserve(TryReserveError),
    Serialize(serde_json::Error),
    Write(io::Error),
    Flush(io::Error),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PayloadTooLarge { max_payload_len } => {
                write!(f, "frame payload exceeds {max_payload_len} bytes")
            },
            Self::UnrepresentableLength => f.write_str("frame length is not representable"),
            Self::ReadHeader(_) => f.write_str("read frame header"),
            Self::ReadReserve(_) => f.write_str("reserve frame payload buffer"),
            Self::ReadBody(_) => f.write_str("read frame payload"),
            Self::Decode(_) => f.write_str("decode frame JSON"),
            Self::EncodeReserve(_) => f.write_str("reserve frame encoding buffer"),
            Self::Serialize(_) => f.write_str("serialize frame JSON"),
            Self::Write(_) => f.write_str("write frame"),
            Self::Flush(_) => f.write_str("flush frame"),
        }
    }
}

impl Error for FrameError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::PayloadTooLarge { .. } | Self::UnrepresentableLength => None,
            Self::ReadHeader(error)
            | Self::ReadBody(error)
            | Self::Write(error)
            | Self::Flush(error) => Some(error),
            Self::ReadReserve(error) | Self::EncodeReserve(error) => Some(error),
            Self::Decode(error) | Self::Serialize(error) => Some(error),
        }
    }
}

/// Checked sizing and blocking frame I/O with a caller-supplied payload limit.
#[derive(Clone, Copy, Debug)]
pub struct FrameCodec {
    max_payload_len: usize,
    max_storage_len: usize,
}

impl FrameCodec {
    /// Set the inclusive payload budget. Each frame also has to fit the wire
    /// length field and the platform's buffer size.
    pub const fn new(max_payload_len: usize) -> Self {
        Self {
            max_payload_len,
            max_storage_len: isize::MAX as usize,
        }
    }

    /// Validate a payload length and compute the total size, including the header.
    pub fn checked_size(&self, payload_len: usize) -> Result<FrameSize, FrameError> {
        if payload_len > self.max_payload_len {
            return Err(self.payload_too_large());
        }
        let wire_len = u32::try_from(payload_len).map_err(|_| FrameError::UnrepresentableLength)?;
        Ok(FrameSize {
            payload_len,
            frame_len: checked_frame_len(payload_len, self.max_storage_len)?,
            wire_len,
        })
    }

    /// Decode a complete header and validate its length without allocating.
    pub fn decode_header(&self, header: [u8; HEADER_LEN]) -> Result<FrameSize, FrameError> {
        let payload_len = usize::try_from(u32::from_be_bytes(header))
            .map_err(|_| FrameError::UnrepresentableLength)?;
        self.checked_size(payload_len)
    }

    /// Read one frame, validating its header before reserving or reading the body.
    /// Header, size, reservation or body errors can leave the stream off a
    /// frame boundary. Discard it unless independently resynchronized.
    pub fn read_payload(&self, reader: &mut impl Read) -> Result<Vec<u8>, FrameError> {
        self.read_payload_with(reader, Vec::try_reserve_exact)
    }

    fn read_payload_with(
        &self,
        reader: &mut impl Read,
        reserve: impl FnOnce(&mut Vec<u8>, usize) -> Result<(), TryReserveError>,
    ) -> Result<Vec<u8>, FrameError> {
        let mut header = [0; HEADER_LEN];
        reader
            .read_exact(&mut header)
            .map_err(FrameError::ReadHeader)?;
        let size = self.decode_header(header)?;
        let mut payload = Vec::new();
        if size.payload_len != 0 {
            reserve(&mut payload, size.payload_len).map_err(FrameError::ReadReserve)?;
            append(&mut payload, std::iter::repeat_n(0, size.payload_len));
            reader
                .read_exact(&mut payload)
                .map_err(FrameError::ReadBody)?;
        }
        Ok(payload)
    }

    /// Read one frame and decode its payload as JSON.
    /// A [`FrameError::Decode`] consumes the entire frame. Earlier errors
    /// have the same recovery constraints as [`Self::read_payload`].
    pub fn read_json<T: DeserializeOwned>(&self, reader: &mut impl Read) -> Result<T, FrameError> {
        self.read_json_with(reader, Vec::try_reserve_exact)
    }

    fn read_json_with<T: DeserializeOwned>(
        &self,
        reader: &mut impl Read,
        reserve: impl FnOnce(&mut Vec<u8>, usize) -> Result<(), TryReserveError>,
    ) -> Result<T, FrameError> {
        let payload = self.read_payload_with(reader, reserve)?;
        serde_json::from_slice(&payload).map_err(FrameError::Decode)
    }

    /// Validate and write a raw frame, then flush. Stream errors can leave a
    /// partial frame on the destination.
    pub fn write_payload(&self, writer: &mut impl Write, payload: &[u8]) -> Result<(), FrameError> {
        let size = self.checked_size(payload.len())?;
        writer
            .write_all(&size.header())
            .map_err(FrameError::Write)?;
        if !payload.is_empty() {
            writer.write_all(payload).map_err(FrameError::Write)?;
        }
        writer.flush().map_err(FrameError::Flush)
    }

    /// Encode one complete compact JSON frame, including its header.
    ///
    /// Size rejection stops normal serde traversal. After a staging reservation
    /// failure, the codec discards subsequent staging writes and returns the
    /// original failure when serialization returns. The limit covers frame
    /// storage. A serializer can perform its own work and allocations.
    pub fn encode_json(&self, value: &(impl Serialize + ?Sized)) -> Result<Vec<u8>, FrameError> {
        self.encode_json_with(value, Vec::try_reserve_exact)
    }

    fn encode_json_with(
        &self,
        value: &(impl Serialize + ?Sized),
        reserve: impl FnMut(&mut Vec<u8>, usize) -> Result<(), TryReserveError>,
    ) -> Result<Vec<u8>, FrameError> {
        let mut staging = FrameWriter::new(*self, reserve)?;
        let result = serde_json::to_writer(&mut staging, value);
        if let Some(error) = staging.failure {
            return Err(error);
        }
        result.map_err(FrameError::Serialize)?;
        let size = self.checked_size(staging.bytes.len() - HEADER_LEN)?;
        staging.bytes[..HEADER_LEN].copy_from_slice(&size.header());
        Ok(staging.bytes)
    }

    /// Stage one JSON frame before writing any bytes, then write and flush it.
    /// Stream errors can leave a partial frame on the destination.
    pub fn write_json(
        &self,
        writer: &mut impl Write,
        value: &(impl Serialize + ?Sized),
    ) -> Result<(), FrameError> {
        self.write_json_with(writer, value, Vec::try_reserve_exact)
    }

    fn write_json_with(
        &self,
        writer: &mut impl Write,
        value: &(impl Serialize + ?Sized),
        reserve: impl FnMut(&mut Vec<u8>, usize) -> Result<(), TryReserveError>,
    ) -> Result<(), FrameError> {
        let frame = self.encode_json_with(value, reserve)?;
        writer.write_all(&frame).map_err(FrameError::Write)?;
        writer.flush().map_err(FrameError::Flush)
    }

    fn payload_too_large(&self) -> FrameError {
        FrameError::PayloadTooLarge {
            max_payload_len: self.max_payload_len,
        }
    }

    fn max_frame_len(&self) -> Result<usize, FrameError> {
        let storage_payload_len = self
            .max_storage_len
            .checked_sub(HEADER_LEN)
            .ok_or(FrameError::UnrepresentableLength)?;
        let wire_payload_len = usize::try_from(u32::MAX).unwrap_or(usize::MAX);
        let max_payload_len = self
            .max_payload_len
            .min(wire_payload_len)
            .min(storage_payload_len);
        Ok(self.checked_size(max_payload_len)?.frame_len)
    }
}

#[cfg(feature = "test-support")]
impl FrameCodec {
    /// Read JSON with a fixture-local reservation function.
    #[doc(hidden)]
    pub fn read_json_with_reserve<T: DeserializeOwned>(
        &self,
        reader: &mut impl Read,
        reserve: impl FnOnce(&mut Vec<u8>, usize) -> Result<(), TryReserveError>,
    ) -> Result<T, FrameError> {
        self.read_json_with(reader, reserve)
    }

    /// Stage JSON with a fixture-local reservation function.
    #[doc(hidden)]
    pub fn encode_json_with_reserve(
        &self,
        value: &(impl Serialize + ?Sized),
        reserve: impl FnMut(&mut Vec<u8>, usize) -> Result<(), TryReserveError>,
    ) -> Result<Vec<u8>, FrameError> {
        self.encode_json_with(value, reserve)
    }

    /// Write JSON with a fixture-local staging reservation function.
    #[doc(hidden)]
    pub fn write_json_with_reserve(
        &self,
        writer: &mut impl Write,
        value: &(impl Serialize + ?Sized),
        reserve: impl FnMut(&mut Vec<u8>, usize) -> Result<(), TryReserveError>,
    ) -> Result<(), FrameError> {
        self.write_json_with(writer, value, reserve)
    }
}

fn checked_frame_len(payload_len: usize, max_storage_len: usize) -> Result<usize, FrameError> {
    payload_len
        .checked_add(HEADER_LEN)
        .filter(|&frame_len| frame_len <= max_storage_len)
        .ok_or(FrameError::UnrepresentableLength)
}

fn growth_additional(
    len: usize,
    capacity: usize,
    required: usize,
    max_frame_len: usize,
) -> Result<usize, FrameError> {
    if required > max_frame_len {
        return Err(FrameError::UnrepresentableLength);
    }
    if required <= capacity {
        return Ok(0);
    }
    let target = capacity.saturating_mul(2).max(required).min(max_frame_len);
    Ok(target - len)
}

fn append(buffer: &mut Vec<u8>, bytes: impl ExactSizeIterator<Item = u8>) {
    assert!(bytes.len() <= buffer.capacity() - buffer.len());
    for byte in bytes {
        buffer.push(byte);
    }
}

struct FrameWriter<R> {
    codec: FrameCodec,
    max_frame_len: usize,
    bytes: Vec<u8>,
    reserve: R,
    failure: Option<FrameError>,
}

impl<R: FnMut(&mut Vec<u8>, usize) -> Result<(), TryReserveError>> FrameWriter<R> {
    fn new(codec: FrameCodec, mut reserve: R) -> Result<Self, FrameError> {
        let max_frame_len = codec.max_frame_len()?;
        let mut bytes = Vec::new();
        reserve(&mut bytes, HEADER_LEN).map_err(FrameError::EncodeReserve)?;
        append(&mut bytes, [0; HEADER_LEN].into_iter());
        Ok(Self {
            codec,
            max_frame_len,
            bytes,
            reserve,
            failure: None,
        })
    }

    fn check_growth(&self, chunk_len: usize) -> Result<usize, FrameError> {
        let used = self.bytes.len() - HEADER_LEN;
        if chunk_len > self.codec.max_payload_len - used {
            return Err(self.codec.payload_too_large());
        }
        let required = self.codec.checked_size(used + chunk_len)?.frame_len;
        growth_additional(
            self.bytes.len(),
            self.bytes.capacity(),
            required,
            self.max_frame_len,
        )
    }
}

impl<R: FnMut(&mut Vec<u8>, usize) -> Result<(), TryReserveError>> Write for FrameWriter<R> {
    fn write(&mut self, chunk: &[u8]) -> io::Result<usize> {
        match &self.failure {
            Some(FrameError::EncodeReserve(_)) => return Ok(chunk.len()),
            Some(_) => return Err(io::ErrorKind::InvalidData.into()),
            None => {},
        }
        let additional = match self.check_growth(chunk.len()) {
            Ok(additional) => additional,
            Err(error) => {
                self.failure = Some(error);
                return Err(io::ErrorKind::InvalidData.into());
            },
        };
        if additional != 0
            && let Err(error) = (self.reserve)(&mut self.bytes, additional)
        {
            self.failure = Some(FrameError::EncodeReserve(error));
            // A writer error would make serde_json allocate an error wrapper.
            return Ok(chunk.len());
        }
        append(&mut self.bytes, chunk.iter().copied());
        Ok(chunk.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "unit/frame.rs"]
mod tests;
