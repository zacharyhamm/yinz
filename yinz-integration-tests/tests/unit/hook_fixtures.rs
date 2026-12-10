//! Test hooks built from their flat JSON.
//!
//! Deserializing drops a key the hook does not know, so a misspelled fixture key would vanish
//! and leave a test passing vacuously. These helpers refuse such a key instead.

use serde_json::Value;
use yinz_types::agent::hook_model::AgentHook;

/// The hook a flat JSON object describes, refusing any key no hook field owns.
#[track_caller]
pub(crate) fn flat_hook(fields: Value) -> AgentHook {
    let lossless = AgentHook::try_from(fields.clone())
        .unwrap_or_else(|error| panic!("not a flat hook: {error}"));
    assert!(
        lossless.unrecognised.is_empty(),
        "unknown hook keys: {:?}",
        lossless.unrecognised.keys().collect::<Vec<_>>()
    );
    serde_json::from_value(fields).expect("a flat hook deserializes")
}
