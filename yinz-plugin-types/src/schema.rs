//! Field-local projections used by the public protocol codecs.
use crate::{compact_bytes, data::PaneContents};
use schemars::{json_schema, JsonSchema, Schema, SchemaGenerator};
use std::borrow::Cow;

pub struct CompactBytes;

impl JsonSchema for CompactBytes {
    fn schema_name() -> Cow<'static, str> {
        "CompactBytes".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "object",
            "properties": {(compact_bytes::MARKER): compact_bytes::base64_schema(generator)},
            "required": [compact_bytes::MARKER],
            "additionalProperties": false
        })
    }
}

// Match canonical decimal keys without using validator-specific integer formats.
// For equal-width strings, enumerate the first digit smaller than the limit.
fn decimal(max: u64) -> String {
    let limit = max.to_string();
    let mut choices = vec!["0".into(), format!("[1-9][0-9]{{0,{}}}", limit.len() - 2)];
    for (i, digit) in limit.bytes().enumerate() {
        let low = u8::from(i == 0);
        if digit > b'0' + low {
            choices.push(format!(
                "{}[{}-{}][0-9]{{{}}}",
                &limit[..i],
                low,
                digit - b'0' - 1,
                limit.len() - i - 1
            ));
        }
    }
    choices.push(limit);
    format!("(?:{})", choices.join("|"))
}

fn numeric_keys(schema: &mut Schema, limit: u64) {
    schema.insert(
        "propertyNames".into(),
        serde_json::json!({
            "pattern": format!("^{}$", decimal(limit)), "not": {"pattern": "[^0-9]"}
        }),
    );
}

pub(crate) fn id_keys(schema: &mut Schema) {
    numeric_keys(schema, u32::MAX.into());
}

pub(crate) fn position_keys(schema: &mut Schema) {
    numeric_keys(schema, u64::MAX);
}

pub(crate) fn report(generator: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "object",
        "propertyNames": {
            "pattern": format!("^(?:terminal|plugin)_{}$", decimal(u32::MAX.into())),
            "not": {"pattern": "[^a-z_0-9]"}
        },
        "additionalProperties": generator.subschema_for::<PaneContents>()
    })
}

pub(crate) fn nonempty_status(schema: &mut Schema) {
    *schema = json_schema!({
        "allOf": [schema, {"anyOf": [
            {"properties": {"records": {"minItems": 1}}},
            {"properties": {"current": {"type": "object"}}}
        ]}]
    });
}
