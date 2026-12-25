use crate::{Actor, Event, Host, Json, Permission, PipeMessage, TaskId};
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

/// A render hook may opt into per-attachment, per-size frame retention.
pub enum Frame {
    /// Display immediately without retaining any history.
    Synchronous(String),
    /// Display and remember this fallback. Call the hook again on the next render.
    Ready(String),
    /// Bind a task just created in this hook. Its callback must call [Host::finish_frame].
    /// A resize cancels the task unless it is a [Host::pick] request.
    /// Save the picker result in plugin state. After a resize the SDK
    /// discards the callback's text and requests a fresh render.
    Pending(TaskId),
}

/// A single mutable instance receives synchronous calls. Deliveries may
/// precede load. Returning true requests a render on this delivery.
pub trait Plugin {
    const CAPABILITIES: Capabilities = Capabilities::NONE;
    /// Called before Ready in every process. Register inert factories and
    /// keep the same roster as the exec manifest. Do no I/O here.
    fn register_workers(_workers: &mut crate::Workers) -> Result<(), crate::Error> {
        Ok(())
    }
    /// Confirm the manifest pane when workers are registered. Override for
    /// conditional panes. Called without an actor or command authority.
    fn pane(_configuration: &BTreeMap<String, String>) -> bool {
        Self::CAPABILITIES.render
    }
    /// Called once with the string map supplied by the host. A successful
    /// return sets the loaded flag for this and all subsequent successes.
    fn load(&mut self, _configuration: BTreeMap<String, String>, _host: &mut Host<'_>) {}
    fn update(&mut self, _event: Event, _host: &mut Host<'_>) -> bool {
        false
    }
    fn pipe(&mut self, _message: PipeMessage, _host: &mut Host<'_>) -> bool {
        false
    }
    /// Until [crate::palette::register] succeeds, the palette payload is the bare guest JSON message. Use [crate::palette::decode] for typed delivery.
    fn palette(&mut self, _message: Json, _host: &mut Host<'_>) {}
    /// Preserves the host's guest projection, including ordered query pairs. Read it with
    /// [crate::web::Request::parse].
    fn web(&mut self, _request: Json, _host: &mut Host<'_>) {}
    /// Return the whole frame. An empty string clears the previous frame.
    fn render(&mut self, _rows: usize, _columns: usize, _host: &mut Host<'_>) -> String {
        String::new()
    }
    /// Override to use deferred frames. Pending work coalesces repeated renders.
    /// A completed frame is reused until a redraw or explicit invalidation.
    fn render_frame(&mut self, rows: usize, columns: usize, host: &mut Host<'_>) -> Frame {
        Frame::Synchronous(self.render(rows, columns, host))
    }
    /// Private completion, independent of ordinary permission events.
    fn permission_result(&mut self, _permission: Permission, _host: &mut Host<'_>) {}
    /// Release only this attachment's state. This turn has no command authority.
    fn retire_client(&mut self, _client: Actor) {}
    /// Start cleanup even before load. See [Host::await_unload]. No cleanup
    /// hook is guaranteed on EOF, transport failure or a guest panic.
    fn unload(&mut self, _host: &mut Host<'_>) {}
}
