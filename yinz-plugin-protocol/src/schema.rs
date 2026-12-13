//! Canonical JSON payloads. Framing, budgets and session state belong to the codecs.
use crate::v1::{HostMessage, RunnerMessage};
use anyhow::{ensure, Context, Result};
use schemars::{
    generate::SchemaSettings, json_schema, transform::RecursiveTransform, JsonSchema, Schema,
    SchemaGenerator,
};
use serde_json::{json, Value};
use std::{
    borrow::Cow,
    fs,
    io::{self, Write},
    path::Path,
};

mod commands;
pub(crate) mod docs;
pub(crate) mod replies;

fn reference(name: &str) -> Value {
    json!({"$ref":format!("#/definitions/{name}")})
}

fn define(defs: &mut Value, name: &str, body: Value) -> Result<()> {
    let definitions = defs.as_object_mut().context("missing definitions")?;
    ensure!(
        definitions.insert(name.to_owned(), body).is_none(),
        "conflicting definition {name}"
    );
    Ok(())
}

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

pub(crate) fn document() -> Result<Value> {
    let generator = SchemaSettings::draft07()
        .for_serialize()
        .with_transform(RecursiveTransform(canonical))
        .into_generator();
    let mut document = generator
        .into_root_schema_for::<PluginProtocolV1>()
        .to_value();
    let defs = &mut document["definitions"];
    commands::project(defs).context("project command writers")?;
    replies::constrain(defs).context("project reply writers")?;
    document.sort_all_objects();
    Ok(document)
}

pub(crate) fn render(document: &Value) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(document).context("serialize plugin schema")?;
    bytes.push(b'\n');
    Ok(bytes)
}

// The guide can contain uncommitted prose. Never truncate it to update the tables.
pub(crate) fn replace_guide(
    guide: &Path,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> Result<()> {
    let guide = guide.canonicalize().context("resolve guide")?;
    let permissions = fs::metadata(&guide)
        .context("read guide permissions")?
        .permissions();
    let staged = guide.with_added_extension(format!("{}.tmp", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(&staged)
        .with_context(|| format!("create {}", staged.display()))?;
    let result = (|| {
        write(&mut file).context("write staged guide")?;
        file.set_permissions(permissions)
            .context("preserve guide permissions")?;
        file.sync_all().context("sync staged guide")?;
        drop(file);
        fs::rename(&staged, &guide).context("replace guide")
    })();
    if result.is_err()
        && let Err(cleanup) = fs::remove_file(&staged)
    {
        return result.context(format!("could not remove {}: {cleanup}", staged.display()));
    }
    result
}

pub(crate) fn update(path: &Path, guide: &Path, check: bool) -> Result<()> {
    let document = document()?;
    let bytes = render(&document)?;
    let tables = docs::tables(&document)?;
    let restore = || {
        format!(
            "restore {} and its generated markers, then run cargo x plugin-schema",
            guide.display()
        )
    };
    let source = fs::read_to_string(guide).with_context(restore)?;
    let (updated, changed) = docs::splice(&source, &tables).with_context(restore)?;
    let existing = match fs::read(path) {
        Ok(saved) => Some(saved),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(err).with_context(|| format!("read {}", path.display())),
    };
    let stale = existing.as_deref() != Some(bytes.as_slice());
    if check {
        let mut drift = Vec::new();
        if stale {
            drift.push(path.display().to_string());
        }
        if !changed.is_empty() {
            drift.push(format!("{} ({})", guide.display(), changed.join(", ")));
        }
        ensure!(
            drift.is_empty(),
            "stale {}: run cargo x plugin-schema",
            drift.join(", ")
        );
        return Ok(());
    }
    if stale {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        }
        fs::write(path, bytes).with_context(|| format!("write {}", path.display()))?;
    }
    if !changed.is_empty() {
        replace_guide(guide, |file| file.write_all(updated.as_bytes()))
            .with_context(|| format!("write {}", guide.display()))?;
    }
    Ok(())
}

/// Regenerate the schema and reference tables, or check both without writing.
pub fn generate(check: bool) -> Result<()> {
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs");
    update(
        &docs.join("schema/plugin-protocol-v1.schema.json"),
        &docs.join("PLUGIN_PROTOCOL.md"),
        check,
    )
}
