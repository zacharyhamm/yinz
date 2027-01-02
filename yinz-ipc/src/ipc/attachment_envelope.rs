//! Inspect only the field extents needed to admit a bounded frame. Prost's
//! generated oneof decoder merges fields and decodes their bodies, so it cannot
//! discriminate ownership or ambiguous declarations before decoding.
use super::{generation, AttachmentGeneration};
use anyhow::ensure;
use prost::encoding::{decode_varint, skip_field, DecodeContext, WireType, MAX_TAG};
use yinz_runtime::errors::prelude::*;

pub(super) enum Direction {
    Client,
    Server,
}

impl Direction {
    fn owner_field(&self) -> u32 {
        match self {
            Self::Client => 46,
            Self::Server => 38,
        }
    }

    fn message_wire_type(&self, field: u32) -> Option<WireType> {
        match (self, field) {
            (Self::Client, 38 | 51 | 55 | 56 | 59) | (Self::Server, 26 | 29 | 45) => {
                Some(WireType::Varint)
            },
            (
                Self::Client,
                1..=13 | 16..=20 | 22..=25 | 27..=45 | 47..=50 | 52..=54 | 57..=58 | 60..=61,
            )
            | (Self::Server, 1..=10 | 12..=16 | 18 | 20..=37 | 39..=44) => {
                Some(WireType::LengthDelimited)
            },
            _ => None,
        }
    }
}

fn fields<'a>(
    bytes: &'a [u8],
    mut visit: impl FnMut(u32, WireType, &'a [u8]) -> Result<()>,
) -> Result<()> {
    scan_fields(bytes, |field, wire, body| visit(field, wire, body?))
}

/// Observe a safely decoded key even when its extent is truncated. A caller
/// may remember the indication, but never scans past an unknown extent.
fn scan_fields<'a>(
    mut bytes: &'a [u8],
    mut visit: impl FnMut(u32, WireType, Result<&'a [u8]>) -> Result<()>,
) -> Result<()> {
    let mut invalid_field = false;
    while !bytes.is_empty() {
        let key = decode_varint(&mut bytes).context("read attachment field key")?;
        let tag = key >> 3;
        let field = attachment_field(tag);
        // An invalid field number can still have a known wire extent.
        invalid_field |= field == 0;
        let Ok(wire) = WireType::try_from(key & 7) else {
            visit(
                field,
                WireType::LengthDelimited,
                Err(anyhow!("invalid wire type")),
            )?;
            bail!("invalid attachment field wire type");
        };
        // A standalone terminator is invalid here, but it has no body.
        // Continue at the next key so it cannot hide a later attachment arm.
        invalid_field |= wire == WireType::EndGroup;
        let extent = (|| {
            let body = if wire == WireType::LengthDelimited {
                let len = usize::try_from(decode_varint(&mut bytes).context("read field length")?)
                    .context("oversized attachment field")?;
                let (body, rest) = bytes
                    .split_at_checked(len)
                    .context("truncated attachment field")?;
                bytes = rest;
                body
            } else {
                match wire {
                    WireType::StartGroup => skip_group(tag, &mut bytes, 0, &mut invalid_field)?,
                    WireType::EndGroup => {},
                    _ => skip_field(wire, field, &mut bytes, DecodeContext::default())
                        .context("skip attachment field")?,
                }
                &[]
            };
            Ok(body)
        })();
        let known_extent = extent.is_ok();
        visit(field, wire, extent)?;
        if !known_extent {
            bail!("unknown IPC field extent");
        }
    }
    ensure!(!invalid_field, "invalid attachment field key");
    Ok(())
}

fn attachment_field(tag: u64) -> u32 {
    if tag <= u64::from(MAX_TAG) {
        tag as u32
    } else {
        0
    }
}

/// Skip through a matching terminator without visiting the group's fields as
/// message arms. A field-number error is remembered even if its body is bounded.
fn skip_group(tag: u64, bytes: &mut &[u8], depth: usize, invalid_field: &mut bool) -> Result<()> {
    // Match prost's nesting bound for groups.
    ensure!(depth < 100, "attachment groups nested too deeply");
    loop {
        let key = decode_varint(bytes).context("read attachment group field key")?;
        let inner_tag = key >> 3;
        let field = attachment_field(inner_tag);
        *invalid_field |= field == 0;
        let wire = WireType::try_from(key & 7).context("read attachment group field wire type")?;
        match wire {
            WireType::StartGroup => skip_group(inner_tag, bytes, depth + 1, invalid_field)?,
            WireType::EndGroup => {
                ensure!(inner_tag == tag, "mismatched attachment group terminator");
                return Ok(());
            },
            _ => skip_field(wire, field, bytes, DecodeContext::default())
                .context("skip attachment group field")?,
        }
    }
}

/// Find provisional intent before oneof or tag validation can erase it.
/// Duplicated assets are examined together for intent, but never admitted.
pub(super) fn native_update_intent(bytes: &[u8]) -> Option<bool> {
    let mut intent = false;
    let mut valid = true;
    let scan = scan_fields(bytes, |field, wire, body| {
        if field == 47 {
            intent = true;
        } else if matches!(field, 7 | 8) {
            let mut revision = 0usize;
            let mut resume = 0usize;
            let mut claim_count = 0usize;
            let mut assets_count = 0usize;
            let scanned = body.and_then(|body| {
                ensure!(wire == WireType::LengthDelimited, "invalid attachment arm");
                fields(body, |field, wire, body| {
                    if field != 1 {
                        return Ok(());
                    }
                    assets_count += 1;
                    let scanned = (|| {
                        ensure!(wire == WireType::LengthDelimited, "invalid assets field");
                        fields(body, |field, wire, _| {
                            match field {
                                18 => {
                                    resume += 1;
                                    valid &= wire == WireType::LengthDelimited;
                                },
                                25 => {
                                    revision += 1;
                                    valid &= wire == WireType::Varint;
                                },
                                26 => {
                                    claim_count += 1;
                                    valid &= wire == WireType::LengthDelimited;
                                },
                                _ => {},
                            }
                            Ok(())
                        })
                    })();
                    if scanned.is_err() {
                        intent = true;
                        valid = false;
                    }
                    Ok(())
                })
            });
            intent |= claim_count != 0 || revision != 0 && resume != 0 || scanned.is_err();
            valid &= scanned.is_ok()
                && assets_count == 1
                && claim_count <= 1
                && revision <= 1
                && resume <= 1;
        }
        Ok(())
    });
    intent.then_some(valid && scan.is_ok())
}

pub(super) struct Envelope<'a> {
    pub kind: u32,
    pub body: &'a [u8],
    pub owner: Option<&'a [u8]>,
}

impl<'a> Envelope<'a> {
    pub fn inspect(bytes: &'a [u8], direction: Direction) -> Result<Self> {
        let mut payload = None;
        let mut owner = None;
        fields(bytes, |field, wire, body| {
            if field == direction.owner_field() {
                ensure!(
                    owner.is_none() && wire == WireType::LengthDelimited,
                    "invalid attachment field"
                );
                owner = Some(body);
            } else if let Some(expected) = direction.message_wire_type(field) {
                ensure!(
                    expected == wire && payload.is_none(),
                    "invalid IPC message discriminator"
                );
                payload = Some((field, body));
            }
            Ok(())
        })?;
        let (kind, body) = payload.context("missing IPC message discriminator")?;
        Ok(Self { kind, body, owner })
    }

    // Called only on a native request whose outer owner field had the wrong length.
    pub fn is_offer(&self) -> Result<bool> {
        if self.kind != 45 {
            return Ok(false);
        }
        let mut arm = None;
        fields(self.body, |field, wire, _| {
            if matches!(field, 1 | 2) {
                ensure!(
                    wire == WireType::LengthDelimited && arm.is_none(),
                    "ambiguous native request arm"
                );
                arm = Some(field);
            }
            Ok(())
        })?;
        Ok(arm == Some(1))
    }

    pub fn advertised_generation(&self) -> Result<Option<AttachmentGeneration>> {
        let mut bytes = None;
        fields(self.body, |field, wire, body| {
            if field == 10 {
                ensure!(
                    wire == WireType::LengthDelimited && bytes.is_none(),
                    "invalid advertised attachment field"
                );
                bytes = Some(body);
            }
            Ok(())
        })?;
        generation(bytes)
    }
}

#[cfg(test)]
#[path = "unit/attachment_envelope.rs"]
mod tests;
