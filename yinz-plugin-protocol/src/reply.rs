//! Bare synchronous successes. The command identifies the reply schema.

use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use yinz_types::{
    compact_bytes::MAX_BYTES,
    data::{CommandType, PaneGitProbe},
    plugin_data::{DataEntityInfo, DataRows, DataValue, DataWatchHandle},
};

use crate::{
    binary_data::{extract, finish, insert, project_rows, restore_rows, take, Bindings},
    positions::{reply_slots, Location, Slot},
    reply_model,
    reply_shape::WireShape,
    reply_validation::{validate, validate_finite_reals},
    ReplyModel, TypedReply,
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

fn check_model(kind: &CommandType, reply: &TypedReply) -> Result<()> {
    let expected = reply_model(kind);
    anyhow::ensure!(
        expected == reply.model(),
        "expected {expected:?}, got {:?}",
        reply.model()
    );
    Ok(())
}

/// Project an already-authorized native producer result. Unlike SDK inputs these
/// have already undergone the command's own projection and may follow effects.
/// Preserve the host's original serde diagnostics and compact byte budgets.
pub fn encode_host_reply(kind: &CommandType, reply: TypedReply) -> Result<Value> {
    check_model(kind, &reply)?;
    reply.encode(kind, Projection::Host)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Projection {
    Host,
    Sdk,
}

/// Encode a bare granted success using the command-selected SDK model.
pub fn encode_typed_reply(kind: &CommandType, reply: TypedReply) -> Result<Value> {
    (|| -> Result<_> {
        check_model(kind, &reply)?;
        validate(&reply)?;
        // Byte-budget and slot errors take precedence over nonfinite values.
        let finite_reals = validate_finite_reals(&reply);
        let wire = reply.encode(kind, Projection::Sdk)?;
        finite_reals?;
        Ok(wire)
    })()
    .with_context(|| format!("encoding {kind} success reply"))
}

/// Decode a bare granted success using the command-selected SDK model.
pub fn decode_typed_reply(kind: &CommandType, value: Value) -> Result<TypedReply> {
    (|| -> Result<_> {
        let reply = reply_model(kind).decode(kind, value)?;
        validate(&reply)?;
        Ok(reply)
    })()
    .with_context(|| format!("decoding {kind} success reply"))
}

pub(crate) fn encode_typed_bytes(
    kind: &CommandType,
    reply: TypedReply,
    projection: Projection,
) -> Result<Value> {
    let reply = match reply {
        TypedReply::FsRead(bytes) => SuccessReply::FsRead(bytes),
        TypedReply::DataFetch(rows) => SuccessReply::DataFetch(rows),
        TypedReply::DataWatch(handle) => SuccessReply::DataWatch(handle),
        TypedReply::DataCatalog(entities) => SuccessReply::DataCatalog(entities),
        TypedReply::GitProbe(probe) => SuccessReply::GetPaneGitProbe(probe),
        _ => unreachable!("selected reply has no byte projection"),
    };
    match projection {
        Projection::Host => encode_reply(kind, reply),
        Projection::Sdk => encode(kind, reply),
    }
}

pub(crate) fn decode_typed_bytes(kind: &CommandType, value: Value) -> Result<TypedReply> {
    Ok(match decode(kind, value, MAX_BYTES, true)? {
        SuccessReply::FsRead(bytes) => TypedReply::FsRead(bytes),
        SuccessReply::DataFetch(rows) => TypedReply::DataFetch(rows),
        SuccessReply::DataWatch(handle) => TypedReply::DataWatch(handle),
        SuccessReply::DataCatalog(entities) => TypedReply::DataCatalog(entities),
        SuccessReply::GetPaneGitProbe(probe) => TypedReply::GitProbe(probe),
        SuccessReply::Json(_) => unreachable!("selected reply has no byte projection"),
    })
}

/// Encode a bare success. The payload variant must match the selected command's schema.
pub fn encode_reply(kind: &CommandType, reply: SuccessReply) -> Result<Value> {
    encode(kind, reply).with_context(|| format!("encoding {kind} success reply"))
}

fn encode(kind: &CommandType, reply: SuccessReply) -> Result<Value> {
    let slots = reply_slots(kind);
    match (reply_model(kind), reply) {
        (ReplyModel::FsRead, SuccessReply::FsRead(bytes)) => insert(
            json!([]),
            slots,
            [(Location::fixed(Slot::FileContents), bytes)].into(),
            false,
        ),
        (ReplyModel::DataFetch, SuccessReply::DataFetch(rows)) => {
            let (value, buffers) = project_rows(&rows)?;
            insert(value, slots, buffers, false)
        },
        (ReplyModel::DataWatch, SuccessReply::DataWatch(handle)) => {
            let (rows, buffers) = project_rows(&handle.rows)?;
            insert(
                json!({"watch_id": handle.watch_id, "rows": rows}),
                slots,
                buffers,
                false,
            )
        },
        (ReplyModel::DataCatalog, SuccessReply::DataCatalog(mut entities)) => {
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
        (ReplyModel::GitProbe, SuccessReply::GetPaneGitProbe(None)) => Ok(Value::Null),
        (ReplyModel::GitProbe, SuccessReply::GetPaneGitProbe(Some(probe))) => {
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
    value: Value,
    limit: usize,
) -> Result<SuccessReply> {
    decode(kind, value, limit, false)
}

fn decode(
    kind: &CommandType,
    mut value: Value,
    limit: usize,
    strict: bool,
) -> Result<SuccessReply> {
    let slots = reply_slots(kind);
    if slots.is_empty() {
        return Ok(SuccessReply::Json(value));
    }
    let model = reply_model(kind);
    let git = model == ReplyModel::GitProbe;
    if git && value.is_null() {
        return Ok(SuccessReply::GetPaneGitProbe(None));
    }
    let mut buffers = extract(&mut value, slots, limit, git)?;
    let shape = strict.then(|| WireShape::of(&value));
    let mut shape_result = Ok(());
    let reply = match model {
        ReplyModel::FsRead => {
            SuccessReply::FsRead(take(&mut buffers, Location::fixed(Slot::FileContents))?)
        },
        ReplyModel::DataFetch => {
            let mut rows = serde_json::from_value(value).context("decoding fetch rows")?;
            shape_result = check_detached_shape(shape, model, &rows);
            restore_rows(&mut rows, &mut buffers)?;
            SuccessReply::DataFetch(rows)
        },
        ReplyModel::DataWatch => {
            let mut handle: DataWatchHandle =
                serde_json::from_value(value).context("decoding watch handle")?;
            shape_result = check_detached_shape(shape, model, &handle);
            restore_rows(&mut handle.rows, &mut buffers)?;
            SuccessReply::DataWatch(handle)
        },
        ReplyModel::DataCatalog => {
            let mut entities: Vec<DataEntityInfo> =
                serde_json::from_value(value).context("decoding catalog entities")?;
            shape_result = check_detached_shape(shape, model, &entities);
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
        ReplyModel::GitProbe => {
            let mut probe: PaneGitProbe =
                serde_json::from_value(value).context("decoding Git probe")?;
            shape_result = check_detached_shape(shape, model, &probe);
            probe.metadata = take(&mut buffers, Location::fixed(Slot::GitMetadata))?;
            probe.config = take(&mut buffers, Location::fixed(Slot::GitConfig))?;
            SuccessReply::GetPaneGitProbe(Some(probe))
        },
        _ => unreachable!("typed reply must have a decoder"),
    };
    finish(&buffers)?;
    shape_result?;
    Ok(reply)
}

fn check_detached_shape(
    shape: Option<WireShape>,
    model: ReplyModel,
    detached: &impl Serialize,
) -> Result<()> {
    if let Some(shape) = shape {
        let canonical = serde_json::to_value(detached).context("projecting reply shape")?;
        shape.check(model, &canonical)?;
    }
    Ok(())
}
