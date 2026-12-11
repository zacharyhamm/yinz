//! JSON event encoding without runtime-specific values.

pub(crate) use yinz_plugin_protocol::encode_event as event_to_json;

#[cfg(test)]
#[path = "unit/event.rs"]
mod tests;
