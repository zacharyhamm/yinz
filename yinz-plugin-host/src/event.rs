//! JSON event encoding without runtime-specific values.

use crate::pipes::CallFailure;
use serde::Deserialize;
use serde_json::{json, Value};
use yinz_plugin_protocol::postcard;
use yinz_runtime::errors::prelude::*;

pub(crate) use yinz_plugin_protocol::encode_event as event_to_json;

pub(crate) fn command_result(id: &str, result: Result<String, CallFailure>) -> String {
    let result = result.map_err(|failure| {
        let (kind, message) = failure.into_kind();
        json!({ "kind": kind, "message": message })
    });
    json!({ "id": id, "result": result }).to_string()
}

pub(crate) fn oversized_command_result(id: &str) -> String {
    command_result(
        id,
        Err(CallFailure::Failed("the reply is too large".into())),
    )
}

/// Only terminal replies have a substitute. Leave ordinary oversized events
/// to the existing skip path, including unrelated custom messages.
pub(crate) fn postcard_failure(event: &Value) -> Result<Option<Value>> {
    if let Some(context) = event.pointer("/RunCommandResult/3") {
        return postcard::failure_event(
            false,
            Deserialize::deserialize(context).context("command context")?,
        )
        .map(Some);
    }
    if let Some(context) = event.pointer("/WebRequestResult/3") {
        return postcard::failure_event(
            true,
            Deserialize::deserialize(context).context("web context")?,
        )
        .map(Some);
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        id: String,
        #[serde(rename = "result")]
        _result: Result<serde::de::IgnoredAny, serde::de::IgnoredAny>,
    }
    if event.pointer("/CustomMessage/0").and_then(Value::as_str) == Some("command-result")
        && let Some(body) = event.pointer("/CustomMessage/1").and_then(Value::as_str)
        && let Ok(reply) = serde_json::from_str::<Reply>(body)
        && reply.id.len() <= crate::yinz_exports::MAX_CALL_ID_BYTES
    {
        return Ok(Some(
            json!({"CustomMessage":["command-result", oversized_command_result(&reply.id)]}),
        ));
    }
    Ok(None)
}

#[cfg(test)]
#[path = "unit/event.rs"]
mod tests;
