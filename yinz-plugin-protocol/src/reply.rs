//! Bare synchronous successes. The command identifies the reply schema.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use yinz_types::{
    compact_bytes::MAX_BYTES,
    data::{CommandType, PaneGitProbe},
    plugin_data::{DataEntityInfo, DataRows, DataValue, DataWatchHandle},
};

use crate::{
    binary_data::{extract, finish, insert, project_rows, restore_rows, take, Bindings},
    positions::{has_typed_reply, reply_slots, Location, Slot},
};

/// The typed successes with compact byte fields, or the opaque JSON of another command.
#[derive(Debug, PartialEq)]
pub enum SuccessReply {
    FsRead(Vec<u8>),
    DataFetch(DataRows),
    DataWatch(DataWatchHandle),
    DataCatalog(Vec<DataEntityInfo>),
    GetPaneGitProbe(Option<PaneGitProbe>),
    Json(Value),
}

impl SuccessReply {
    fn payload_kind(&self) -> &'static str {
        match self {
            Self::FsRead(_) => "FsRead",
            Self::DataFetch(_) => "DataFetch",
            Self::DataWatch(_) => "DataWatch",
            Self::DataCatalog(_) => "DataCatalog",
            Self::GetPaneGitProbe(_) => "GetPaneGitProbe",
            Self::Json(_) => "Json",
        }
    }
}

/// Encode a bare success. The payload variant must match the selected command's schema.
pub fn encode_reply(kind: &CommandType, reply: SuccessReply) -> Result<Value> {
    encode(kind, reply).with_context(|| format!("encoding {kind} success reply"))
}

fn encode(kind: &CommandType, reply: SuccessReply) -> Result<Value> {
    let slots = reply_slots(kind);
    match (kind, reply) {
        (CommandType::FsRead, SuccessReply::FsRead(bytes)) => insert(
            json!([]),
            slots,
            [(Location::fixed(Slot::FileContents), bytes)].into(),
            false,
        ),
        (CommandType::DataFetch, SuccessReply::DataFetch(rows)) => {
            let (value, buffers) = project_rows(&rows)?;
            insert(value, slots, buffers, false)
        },
        (CommandType::DataWatch, SuccessReply::DataWatch(handle)) => {
            let (rows, buffers) = project_rows(&handle.rows)?;
            insert(
                json!({"watch_id": handle.watch_id, "rows": rows}),
                slots,
                buffers,
                false,
            )
        },
        (CommandType::DataCatalog, SuccessReply::DataCatalog(mut entities)) => {
            let mut buffers = Bindings::new();
            for (entity, info) in entities.iter_mut().enumerate() {
                for (attribute, attr) in info.def.attrs.iter_mut().enumerate() {
                    if let Some(DataValue::Blob(bytes)) = &mut attr.default {
                        buffers.insert(
                            Location::repeated(Slot::CatalogDefault, entity, attribute),
                            std::mem::take(bytes),
                        );
                    }
                }
            }
            let value = serde_json::to_value(entities).context("projecting data catalog")?;
            insert(value, slots, buffers, false)
        },
        (CommandType::GetPaneGitProbe, SuccessReply::GetPaneGitProbe(None)) => Ok(Value::Null),
        (CommandType::GetPaneGitProbe, SuccessReply::GetPaneGitProbe(Some(probe))) => {
            let value = json!({
                "host": probe.host, "cwd": probe.cwd, "exit_code": probe.exit_code,
                "metadata": [], "config": [],
            });
            let buffers: Bindings<Vec<u8>> = [
                (Location::fixed(Slot::GitMetadata), probe.metadata),
                (Location::fixed(Slot::GitConfig), probe.config),
            ]
            .into();
            insert(value, slots, buffers, true)
        },
        (_, SuccessReply::Json(value)) if slots.is_empty() => Ok(value),
        (_, reply) => bail!(
            "reply kind {kind} does not accept {} payload",
            reply.payload_kind()
        ),
    }
}

/// Interpret a bare success according to the supplied command. Compact and legacy
/// representations may overlap between schemas.
pub fn decode_reply(kind: &CommandType, value: Value) -> Result<SuccessReply> {
    decode_with_limit(kind, value, MAX_BYTES)
        .with_context(|| format!("decoding {kind} success reply"))
}

pub(crate) fn decode_with_limit(
    kind: &CommandType,
    mut value: Value,
    limit: usize,
) -> Result<SuccessReply> {
    if !has_typed_reply(kind) {
        return Ok(SuccessReply::Json(value));
    }
    let git = matches!(kind, CommandType::GetPaneGitProbe);
    if git && value.is_null() {
        return Ok(SuccessReply::GetPaneGitProbe(None));
    }
    let mut buffers = extract(&mut value, reply_slots(kind), limit, git)?;
    let reply = match kind {
        CommandType::FsRead => {
            SuccessReply::FsRead(take(&mut buffers, Location::fixed(Slot::FileContents))?)
        },
        CommandType::DataFetch => {
            let mut rows = serde_json::from_value(value).context("decoding fetch rows")?;
            restore_rows(&mut rows, &mut buffers)?;
            SuccessReply::DataFetch(rows)
        },
        CommandType::DataWatch => {
            let mut handle: DataWatchHandle =
                serde_json::from_value(value).context("decoding watch handle")?;
            restore_rows(&mut handle.rows, &mut buffers)?;
            SuccessReply::DataWatch(handle)
        },
        CommandType::DataCatalog => {
            let mut entities: Vec<DataEntityInfo> =
                serde_json::from_value(value).context("decoding catalog entities")?;
            for (entity, info) in entities.iter_mut().enumerate() {
                for (attribute, attr) in info.def.attrs.iter_mut().enumerate() {
                    if let Some(DataValue::Blob(bytes)) = &mut attr.default {
                        *bytes = take(
                            &mut buffers,
                            Location::repeated(Slot::CatalogDefault, entity, attribute),
                        )?;
                    }
                }
            }
            SuccessReply::DataCatalog(entities)
        },
        CommandType::GetPaneGitProbe => {
            let mut probe: PaneGitProbe =
                serde_json::from_value(value).context("decoding Git probe")?;
            probe.metadata = take(&mut buffers, Location::fixed(Slot::GitMetadata))?;
            probe.config = take(&mut buffers, Location::fixed(Slot::GitConfig))?;
            SuccessReply::GetPaneGitProbe(Some(probe))
        },
        _ => unreachable!("typed reply must have a decoder"),
    };
    finish(&buffers)?;
    Ok(reply)
}
