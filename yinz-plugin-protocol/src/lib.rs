//! Runner framing, bare plugin message codecs and compact byte positions.
//!
//! Enable the `process-supervisor` Cargo feature on Linux or macOS to use
//! the `supervisor` module for child and process-group cleanup and owned
//! nonblocking standard streams.

#![cfg_attr(not(test), forbid(unsafe_code))]

mod action_versions;
mod binary_data;
mod command;
mod command_validation;
mod encode;
mod event;
#[cfg(all(
    feature = "process-supervisor",
    any(target_os = "linux", target_os = "macos")
))]
pub mod exchange;
pub mod frame;
mod launch_reply;
mod permission;
mod pick_request_reply;
mod positions;
pub mod postcard;
mod provider_fields;
mod reply;
pub mod reply_models;
mod reply_shape;
mod reply_validation;
#[cfg(all(
    feature = "process-supervisor",
    any(target_os = "linux", target_os = "macos")
))]
pub mod supervisor;

pub use action_versions::{
    action_added_in, action_is_withheld, withheld_action_kinds, withhold_actions, DOCUMENTED_SDK,
    SDK_RUNNER,
};
pub use command::decode_command;
pub use command_validation::validate_command_native_metadata;
pub use encode::encode_command;
pub use event::{
    decode_event, decode_event_lenient, encode_event, json_form, make_pane_paths_readable,
};
pub use launch_reply::{decode_launch_reply, encode_launch_reply, LaunchReply};
pub use permission::command_permission;
pub use pick_request_reply::{decode_pick_request_reply, encode_pick_request_reply};
pub use positions::{
    has_typed_reply, is_compact_command_byte_path, is_event_byte_path, is_reply_byte_path,
};
pub use provider_fields::{prepare_provider_event, PROVIDER_FIELDS};
pub use reply::{
    decode_reply, decode_typed_reply, encode_host_reply, encode_reply, encode_typed_reply,
    SuccessReply,
};
pub use reply_models::{
    reply_model, DumpSessionLayout, FocusedPaneInfo, LaunchReplyModel, ReplyModel, TypedReply,
    ValidatedProjectMatch,
};

#[cfg(test)]
#[path = "unit/command.rs"]
mod command_tests;
#[cfg(test)]
#[path = "unit/command_validation.rs"]
mod command_validation_tests;
#[cfg(test)]
#[path = "unit/encode.rs"]
mod encode_tests;
#[cfg(test)]
#[path = "unit/event.rs"]
mod event_tests;
#[cfg(test)]
#[path = "unit/legacy_wire.rs"]
mod legacy_wire_tests;
#[cfg(test)]
#[path = "unit/positions.rs"]
mod positions_tests;
#[cfg(test)]
#[path = "unit/reply.rs"]
mod reply_tests;

pub mod v1;
#[cfg(test)]
#[path = "unit/v1.rs"]
mod v1_tests;

#[cfg(any(test, feature = "schema"))]
pub mod schema;

#[cfg(test)]
#[path = "unit/schema.rs"]
mod schema_tests;
