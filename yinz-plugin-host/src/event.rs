//! Guest event encoding and pre-write completion failures.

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

/// Only terminal replies have a substitute. Leave ordinary oversized events
/// to the existing skip path, including unrelated custom messages.
pub(crate) fn postcard_failure(operation: &mut v1::Operation) -> Result<bool> {
    use v1::Operation as Op;
    match operation {
        Op::ParentUpdate { event } | Op::WorkerEvent { event } => {
            **event = match event.as_mut() {
                Event::RunCommandResult(_, _, _, context) => {
                    postcard::native_failure_event(false, std::mem::take(context))
                },
                Event::WebRequestResult(_, _, _, context) => {
                    postcard::native_failure_event(true, std::mem::take(context))
                },
                Event::PickResult(pick) => {
                    pick.result = Err(RESULT_TOO_LARGE.into());
                    return Ok(true);
                },
                Event::WebRequestStreamChunk {
                    done: true, error, ..
                } => {
                    *error = Some(RESULT_TOO_LARGE.into());
                    return Ok(true);
                },
                Event::CustomMessage(name, body) => {
                    let Some(error) = custom_failure(name, body)? else {
                        return Ok(false);
                    };
                    error
                },
                _ => return Ok(false),
            };
        },
        Op::Update(delivery) | Op::Event(delivery) => {
            let Some(error) = legacy_failure(&delivery.event)? else {
                return Ok(false);
            };
            delivery.event = error;
        },
        _ => return Ok(false),
    }
    Ok(true)
}

const RESULT_TOO_LARGE: &str = "result exceeds Postcard limits";

fn legacy_failure(event: &Value) -> Result<Option<Value>> {
    if let Some(id) = event
        .pointer("/PickResult/request_id")
        .and_then(Value::as_str)
    {
        return Ok(Some(json!({"PickResult": {
            "request_id": id, "result": {"Err": RESULT_TOO_LARGE}
        }})));
    }
    if event
        .pointer("/WebRequestStreamChunk/done")
        .and_then(Value::as_bool)
        == Some(true)
        && let Some(id) = event
            .pointer("/WebRequestStreamChunk/stream_id")
            .and_then(Value::as_str)
    {
        return event_to_json(&Event::WebRequestStreamChunk {
            stream_id: id.into(),
            chunk: vec![],
            done: true,
            error: Some(RESULT_TOO_LARGE.into()),
        })
        .map(Some);
    }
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
    if let Some(name) = event.pointer("/CustomMessage/0").and_then(Value::as_str)
        && let Some(body) = event.pointer("/CustomMessage/1").and_then(Value::as_str)
        && let Some(error) = custom_failure(name, body)?
    {
        return event_to_json(&error).map(Some);
    }
    Ok(None)
}

fn custom_failure(name: &str, body: &str) -> Result<Option<Event>> {
    use postcard::AgentCompletion;
    use serde::de::IgnoredAny;

    // Read only the correlation ID. The result itself may be very large.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct AgentReply {
        id: String,
        response: Option<IgnoredAny>,
        reply: Option<IgnoredAny>,
    }

    match name {
        "command-result" => {
            Ok(named_failure(body).map(|error| Event::CustomMessage(name.into(), error)))
        },
        "agent-response" | "agent-view-response" => {
            let Ok(payload) = serde_json::from_str::<AgentReply>(body) else {
                return Ok(None);
            };
            let completion = match (name, payload.response, payload.reply) {
                ("agent-response", Some(_), None) => AgentCompletion::Control,
                ("agent-view-response", None, Some(_)) => AgentCompletion::View,
                _ => return Ok(None),
            };
            completion.failure(&payload.id).map(Some)
        },
        _ => Ok(None),
    }
}

fn named_failure(body: &str) -> Option<String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        id: String,
        #[serde(rename = "result")]
        _result: Result<serde::de::IgnoredAny, serde::de::IgnoredAny>,
    }
    let reply = serde_json::from_str::<Reply>(body).ok()?;
    (reply.id.len() <= crate::yinz_exports::MAX_CALL_ID_BYTES)
        .then(|| oversized_command_result(&reply.id))
}

#[cfg(test)]
#[path = "unit/event.rs"]
mod tests;
