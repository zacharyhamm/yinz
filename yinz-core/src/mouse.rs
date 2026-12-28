//! Mouse transitions shared by terminal input decoders and the plugin protocol.

use serde::{Deserialize, Serialize};

/// The transition reported by a mouse event.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Copy, Clone, Hash, PartialEq, Eq, Deserialize, Serialize)]
pub enum MouseEventType {
    /// A mouse button was pressed.
    Press,
    /// A mouse button was released.
    Release,
    /// The pointer moved, possibly with a button held.
    Motion,
}
