//! JSON event encoding without runtime-specific values.

use crate::pipes::CallFailure;
use serde::Deserialize;
use serde_json::{json, Value};
use yinz_plugin_protocol::{postcard, v1};
use yinz_runtime::errors::prelude::*;
use yinz_types::data::Event;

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

// Keep the request context, including the SDK task token. Match the host's
// ordinary execution and HTTP failure conventions, with no response data.
enum Completion<'a> {
    Run(&'a Value),
    Web(&'a Value),
}

impl Completion<'_> {
    fn failure(self) -> Result<Value> {
        let reason = b"result exceeds Postcard limits".to_vec();
        let event = match self {
            Self::Run(context) => Event::RunCommandResult(
                Some(2),
                vec![],
                reason,
                Deserialize::deserialize(context).context("command context")?,
            ),
            Self::Web(context) => Event::WebRequestResult(
                400,
                Default::default(),
                reason,
                Deserialize::deserialize(context).context("web context")?,
            ),
        };
        event_to_json(&event)
    }
}

/// A request near the opaque limit might leave no room even for its error.
pub(crate) fn check_postcard_completion(
    command: &Value,
    selection: &postcard::Negotiated,
    worker: bool,
) -> Result<()> {
    let completion = if let Some(context) = command.pointer("/RunCommand/3") {
        Completion::Run(context)
    } else if let Some(context) = command.pointer("/WebRequest/4") {
        Completion::Web(context)
    } else {
        return Ok(());
    };
    let failure = completion.failure()?;
    let payload = if selection.separates_event_tag(worker) {
        failure
            .as_object()
            .filter(|map| map.len() == 1)
            .and_then(|map| map.values().next())
            .context("expected a tagged completion")?
    } else {
        &failure
    };
    v1::FrameCodec::new(postcard::MAX_JSON)
        .encode_json(payload)
        .context("request context exceeds Postcard completion budget")?;
    Ok(())
}

/// Only terminal replies have a substitute. Leave ordinary oversized events
/// to the existing skip path, including unrelated custom messages.
pub(crate) fn postcard_failure(event: &Value) -> Result<Option<Value>> {
    if let Some(context) = event.pointer("/RunCommandResult/3") {
        return Completion::Run(context).failure().map(Some);
    }
    if let Some(context) = event.pointer("/WebRequestResult/3") {
        return Completion::Web(context).failure().map(Some);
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
