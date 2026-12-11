use anyhow::{ensure, Context, Error, Result};
use serde_json::Value;
use yinz_types::pick::{PickCommand, PickRequest};

/// Encode granted `Pick(Request)` success as a bare object or `null` for no request.
///
/// Supplied roots must contain exactly one nonempty, NUL-free path string. Invalid
/// options and an unrepresentable cwd produce errors, as do other `Pick` selectors.
pub fn encode_pick_request_reply(
    command: &PickCommand,
    request: Option<&PickRequest>,
) -> Result<Value> {
    ensure!(
        matches!(command, PickCommand::Request),
        "expected Pick(Request)"
    );
    encode(request)
}

pub(crate) fn encode(request: Option<&PickRequest>) -> Result<Value> {
    if let Some(request) = request {
        request
            .options
            .validate()
            .map_err(Error::msg)
            .context("validating Pick(Request) success reply")?;
    }
    serde_json::to_value(request).context("encoding Pick(Request) success reply")
}

/// Decode granted `Pick(Request)` success from a bare object or `null` for no request.
///
/// Historical replies may supply multiple nonempty, NUL-free roots, which retain
/// their order and duplicates. A nested `options.recursive` boolean or null is
/// accepted and discarded. The other optional fields may be missing or null.
/// Other `Pick` selectors produce errors even for a null payload.
pub fn decode_pick_request_reply(
    command: &PickCommand,
    value: Value,
) -> Result<Option<PickRequest>> {
    ensure!(
        matches!(command, PickCommand::Request),
        "expected Pick(Request)"
    );
    decode(value)
}

pub(crate) fn decode(mut value: Value) -> Result<Option<PickRequest>> {
    if value.is_null() {
        return Ok(None);
    }

    let fields = value
        .as_object_mut()
        .context("expected a Pick(Request) object")?;
    ensure!(
        fields.len() == 2 && fields.get("cwd").is_some_and(Value::is_string),
        "expected only options and a string cwd in Pick(Request)"
    );
    let options = fields
        .get_mut("options")
        .and_then(Value::as_object_mut)
        .context("expected a Pick(Request) options object")?;
    ensure!(
        matches!(
            options.get("kind").and_then(Value::as_str),
            Some("file" | "directory")
        ),
        "expected Pick(Request) options.kind to be a file or directory string"
    );
    if let Some(recursive) = options.get("recursive") {
        ensure!(
            recursive.is_boolean() || recursive.is_null(),
            "expected Pick(Request) options.recursive to be a boolean or null"
        );
        options.shift_remove("recursive");
    }

    let request: PickRequest =
        serde_json::from_value(value).context("decoding Pick(Request) success reply")?;
    request
        .options
        .validate_for_request_reply_read()
        .map_err(Error::msg)
        .context("validating Pick(Request) success reply")?;
    Ok(Some(request))
}
