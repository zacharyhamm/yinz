use crate::{Actor, Event, Host, Json, Permission, PipeMessage};
use std::collections::BTreeMap;

/// Optional deliveries advertised in Ready. Each flag defaults to false.
#[derive(Clone, Copy, Debug, Default)]
pub struct Capabilities {
    pub render: bool,
    pub pipe: bool,
    pub palette: bool,
    pub web: bool,
}
impl Capabilities {
    pub const NONE: Self = Self {
        render: false,
        pipe: false,
        palette: false,
        web: false,
    };
    pub(crate) fn names(self) -> Vec<String> {
        [
            ("render", self.render),
            ("pipe", self.pipe),
            ("palette", self.palette),
            ("web", self.web),
        ]
        .into_iter()
        .filter(|(_, enabled)| *enabled)
        .map(|(name, _)| name.to_owned())
        .collect()
    }
}

/// A single mutable instance receives synchronous calls. Deliveries may
/// precede load. Returning true requests a render on this delivery.
pub trait Plugin {
    const CAPABILITIES: Capabilities = Capabilities::NONE;
    /// Called once with the string map supplied by the host. A successful
    /// return sets the loaded flag for this and all subsequent successes.
    fn load(&mut self, _configuration: BTreeMap<String, String>, _host: &mut Host<'_>) {}
    fn update(&mut self, _event: Event, _host: &mut Host<'_>) -> bool {
        false
    }
    fn pipe(&mut self, _message: PipeMessage, _host: &mut Host<'_>) -> bool {
        false
    }
    /// The palette payload is the bare guest JSON message.
    fn palette(&mut self, _message: Json, _host: &mut Host<'_>) {}
    /// Preserves the host's guest projection, including ordered query pairs.
    fn web(&mut self, _request: Json, _host: &mut Host<'_>) {}
    /// Return the whole frame. An empty string clears the previous frame.
    fn render(&mut self, _rows: usize, _columns: usize, _host: &mut Host<'_>) -> String {
        String::new()
    }
    /// Private completion, independent of ordinary permission events.
    fn permission_result(&mut self, _permission: Permission, _host: &mut Host<'_>) {}
    /// Release only this attachment's state. This turn has no command authority.
    fn retire_client(&mut self, _client: Actor) {}
    /// Synchronous cleanup, even when load was never called. No cleanup
    /// hook is guaranteed on EOF, transport failure or a guest panic.
    fn unload(&mut self, _host: &mut Host<'_>) {}
}
