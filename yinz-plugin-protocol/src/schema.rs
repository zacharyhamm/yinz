//! Canonical JSON payloads. Framing, budgets and session state belong to the codecs.
use crate::v1::{HostMessage, RunnerMessage};
use anyhow::{ensure, Context, Result};
use schemars::{
    generate::SchemaSettings, json_schema, transform::RecursiveTransform, JsonSchema, Schema,
    SchemaGenerator,
};
use serde_json::{json, Value};
use std::{borrow::Cow, fs, path::Path};

struct PluginProtocolV1;

impl JsonSchema for PluginProtocolV1 {
    fn schema_name() -> Cow<'static, str> {
        "PluginProtocolV1".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        json_schema!({"oneOf": [
            generator.subschema_for::<HostMessage>(),
            generator.subschema_for::<RunnerMessage>()
        ]})
    }
}

pub(crate) fn generation(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": ["string", "null"],
        "maxLength": 36,
        "pattern": "^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$"
    })
}

fn canonical(schema: &mut Schema) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    // Reader defaults and Rust doc comments aren't part of the writer contract.
    object.remove("default");
    object.remove("description");
    if object.contains_key("properties") && object.contains_key("type") {
        object.insert("additionalProperties".into(), Value::Bool(false));
    }
    if let Some(nanos) = object
        .get_mut("definitions")
        .and_then(|defs| defs.pointer_mut("/Duration/properties/nanos"))
    {
        // std::time::Duration normalizes the fractional part on construction.
        nanos["maximum"] = json!(999_999_999);
    }
    // Draft 7 format names alone do not constrain integer widths. Use fixed
    // 64-bit wire bounds for pointer-sized values on every generator host.
    let (min, max) = match object.get("format").and_then(Value::as_str) {
        Some("uint32") => (json!(0), json!(u32::MAX)),
        Some("uint64" | "uint") => (json!(0), json!(u64::MAX)),
        Some("int32") => (json!(i32::MIN), json!(i32::MAX)),
        Some("int64" | "int") => (json!(i64::MIN), json!(i64::MAX)),
        _ => return,
    };
    object.insert("minimum".into(), min);
    object.entry("maximum").or_insert(max);
}

pub(crate) fn render() -> Result<Vec<u8>> {
    let generator = SchemaSettings::draft07()
        .for_serialize()
        .with_transform(RecursiveTransform(canonical))
        .into_generator();
    let mut document = generator
        .into_root_schema_for::<PluginProtocolV1>()
        .to_value();
    document.sort_all_objects();
    let mut bytes = serde_json::to_vec_pretty(&document).context("serialize plugin schema")?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub(crate) fn update(path: &Path, check: bool) -> Result<()> {
    let bytes = render()?;
    let existing = fs::read(path);
    if check {
        let repair = || format!("{}: run cargo x plugin-schema", path.display());
        let saved = existing.with_context(repair)?;
        ensure!(saved == bytes, "stale schema at {}", repair());
    } else if existing.as_deref().ok() != Some(bytes.as_slice()) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        }
        fs::write(path, bytes).with_context(|| format!("write {}", path.display()))?;
    }
    Ok(())
}

/// Write the workspace artifact, or compare it without changing the filesystem.
pub fn generate(check: bool) -> Result<()> {
    update(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../docs/schema/plugin-protocol-v1.schema.json")
            .as_path(),
        check,
    )
}
