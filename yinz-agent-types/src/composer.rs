//! A provider's report of whether its agent's composer holds anything.
//!
//! The hook key `composer` carries it, and `agent clear-draft` relies on it for plugin agents,
//! whose layout Yinz cannot read. It never carries draft text: the only text it may repeat is
//! the marker that Yinz itself pasted.
use serde::{de::Error as _, Deserialize, Deserializer, Serialize};

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComposerState {
    Empty,
    NotEmpty,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComposerReport {
    pub state: ComposerState,
    /// The last Yinz marker the hook saw in the composer, also after it was cleared.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "marker"
    )]
    pub marker: Option<String>,
}

/// Whether `text` has the form of a marker that Yinz pastes: `yz` and eight lowercase hex digits.
pub fn is_marker(text: &str) -> bool {
    text.strip_prefix("yz").is_some_and(|digits| {
        digits.len() == 8
            && digits
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// The error leaves the value out, because a faulty hook may have put draft text there.
fn marker<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    let text = String::deserialize(deserializer)?;
    if is_marker(&text) {
        Ok(Some(text))
    } else {
        Err(D::Error::custom("composer marker is malformed"))
    }
}
