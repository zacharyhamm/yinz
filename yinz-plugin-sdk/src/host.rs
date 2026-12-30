use crate::{
    capture::Buffer,
    palette::{Command, Reply, Scope},
    protocol, v1,
    wire::Callback,
    Actor, CommandType, Error, Json, PermissionType, PluginCommand, PluginIds, TypedReply,
};
use std::{io::Write, path::PathBuf};

/// Authority for one acting hook. All callbacks carry exactly its actor.
pub struct Host<'a> {
    pub(crate) actor: &'a Actor,
    pub(crate) context: &'a v1::Initialize,
    pub(crate) wire: &'a mut dyn Callback,
    pub(crate) display: &'a mut dyn Write,
    pub(crate) log: &'a mut Buffer,
    pub(crate) redraw: bool,
    pub(crate) tasks: &'a mut crate::deferred::Tasks,
    pub(crate) cleanup: bool,
    pub(crate) frame: Option<crate::deferred::Completion>,
}
impl Host<'_> {
    /// Exact client and optional attachment supplied for this turn.
    pub fn actor(&self) -> &Actor {
        self.actor
    }
    /// Immutable instance identity, paths, server metadata and runner JSON.
    pub fn context(&self) -> &v1::Initialize {
        self.context
    }
    /// Mark this turn dirty. The host decides when to render.
    pub fn request_render(&mut self) {
        self.redraw = true
    }
    /// Write UTF-8 plugin output. The complete port is checked at hook return.
    pub fn output(&mut self) -> &mut dyn Write {
        self.display
    }
    /// Append a diagnostic line, including a trailing newline.
    pub fn log(&mut self, text: &str) {
        self.log.append(text.as_bytes());
        self.log.append(b"\n");
    }
    /// Send an opaque bare command and preserve its success JSON.
    pub fn raw_json(&mut self, command: Json) -> Result<Json, Error> {
        let success = self.direct(protocol::postcard::Request::Raw(command), None)?;
        self.wire.raw_success(success)
    }
    /// Encode the typed command, leaving its success JSON untouched.
    pub fn call_raw(&mut self, command: PluginCommand) -> Result<Json, Error> {
        let success = self.direct(command.into(), None)?;
        self.wire.raw_success(success)
    }
    fn typed(
        &mut self,
        command: PluginCommand,
        permission_id: Option<String>,
    ) -> Result<TypedReply, Error> {
        let kind = CommandType::from(&command);
        self.direct(command.into(), permission_id)?
            .typed(kind)
            .map_err(|e| {
                Error::Reply(format!(
                    "expected {:?}: {e:#}",
                    protocol::reply_model(&kind)
                ))
            })
    }
    /// Send one command and validate the granted success against its model.
    /// Host errors remain available verbatim in [Error::Host].
    pub fn command(&mut self, command: PluginCommand) -> Result<TypedReply, Error> {
        self.typed(command, None)
    }
    /// Extract one result after a single typed command.
    pub fn call<T>(
        &mut self,
        command: PluginCommand,
        extract: impl FnOnce(TypedReply) -> Option<T>,
    ) -> Result<T, Error> {
        extract(self.command(command)?)
            .ok_or_else(|| Error::Reply("extractor rejected result".into()))
    }
    /// Enqueue a job on a named worker under the current actor.
    pub fn post_worker(&mut self, worker: &str, name: &str, payload: &str) -> Result<(), Error> {
        self.call_unit(PluginCommand::PostMessageTo(
            crate::types::data::PluginMessage::new_to_worker(worker, name, payload),
        ))
    }
    /// Send a CustomMessage to the subscribed parent.
    pub fn post_plugin(&mut self, name: &str, payload: &str) -> Result<(), Error> {
        self.call_unit(PluginCommand::PostMessageToPlugin(
            crate::types::data::PluginMessage::new_to_plugin(name, payload),
        ))
    }
    pub(crate) fn call_unit(&mut self, command: PluginCommand) -> Result<(), Error> {
        self.call(command, |reply| match reply {
            TypedReply::Unit(()) => Some(()),
            _ => None,
        })
    }
    /// Add or replace a local entry in the builtin right-click menu.
    pub fn put_context_menu_entry(&mut self, entry: crate::ContextMenuEntry) -> Result<(), Error> {
        self.call_unit(PluginCommand::PutContextMenuEntry(entry))
    }

    /// Withdraw an entry and invalidate outstanding choices for it.
    pub fn remove_context_menu_entry(&mut self, id: &str) -> Result<(), Error> {
        self.call_unit(PluginCommand::RemoveContextMenuEntry(id.to_owned()))
    }

    /// Receive local IDs in Event::ContextMenuEntryActivated.
    pub fn subscribe_context_menu_activations(&mut self) -> Result<(), Error> {
        self.call_unit(PluginCommand::Subscribe(
            [crate::types::data::EventType::ContextMenuEntryActivated].into(),
        ))
    }

    /// Add or replace a segment by publisher-local ID. Replacing an actionable
    /// segment invalidates its previous handle, even when its text is unchanged.
    pub fn put_status_segment(&mut self, segment: crate::StatusSegment) -> Result<(), Error> {
        self.call_unit(PluginCommand::PutStatusSegment(segment))
    }

    /// Remove this publisher's segment if present.
    pub fn remove_status_segment(&mut self, id: &str) -> Result<(), Error> {
        self.call_unit(PluginCommand::RemoveStatusSegment(id.to_owned()))
    }

    /// Receive this publisher's local IDs in Event::StatusSegmentActivated.
    pub fn subscribe_status_activations(&mut self) -> Result<(), Error> {
        self.call_unit(PluginCommand::Subscribe(
            [crate::types::data::EventType::StatusSegmentActivated].into(),
        ))
    }

    /// Receive an initial Event::StatusSegments and subsequent replacement snapshots.
    pub fn subscribe_status_segments(&mut self) -> Result<(), Error> {
        self.call_unit(PluginCommand::Subscribe(
            [crate::types::data::EventType::StatusSegments].into(),
        ))
    }

    /// Queue an activation from the current attachment. The publisher's executor
    /// checks visibility and revision again before delivering it.
    pub fn activate_status_segment(&mut self, handle: &str) -> Result<(), Error> {
        self.call_unit(PluginCommand::ActivateStatusSegment(handle.to_owned()))
    }

    /// Register a provider with a caller-owned token. Success only acknowledges the command.
    pub fn palette_register(
        &mut self,
        id: &str,
        title: &str,
        registration: &str,
        static_actions: bool,
    ) -> Result<(), Error> {
        self.call_unit(Self::palette_registration(
            id,
            title,
            registration,
            static_actions,
        ))
    }
    pub(crate) fn palette_registration(
        id: &str,
        title: &str,
        registration: &str,
        static_actions: bool,
    ) -> PluginCommand {
        PluginCommand::CommandPalette(Command::Register {
            id: id.into(),
            title: title.into(),
            registration: registration.into(),
            static_actions,
        })
    }
    /// Send the original result so the host can release handles even on validation failure.
    pub fn palette_reply(
        &mut self,
        scope: Scope,
        result: Result<Reply, String>,
    ) -> Result<(), Error> {
        self.call_unit(PluginCommand::CommandPalette(Command::Reply {
            scope,
            result,
        }))
    }
    /// Suspend or resume the palette only for a pending `Execute` scope.
    pub fn palette_suspend(&mut self, scope: Scope, suspended: bool) -> Result<(), Error> {
        self.call_unit(PluginCommand::CommandPalette(Command::Suspend {
            scope,
            suspended,
        }))
    }
    /// Close the palette early for a pending `Execute` scope.
    /// Keep a copy of the scope for [Self::palette_reply] when work finishes.
    /// The host uses that reply for feedback and ignores any returned view.
    pub fn palette_close(&mut self, scope: Scope) -> Result<(), Error> {
        self.call_unit(PluginCommand::CommandPalette(Command::Close { scope }))
    }
    /// Withdraw a provider while live. The host removes it automatically on disposal.
    pub fn palette_unregister(&mut self, registration: &str) -> Result<(), Error> {
        self.call_unit(PluginCommand::CommandPalette(Command::Unregister {
            registration: registration.into(),
        }))
    }
    pub fn get_plugin_ids(&mut self) -> Result<PluginIds, Error> {
        self.call(PluginCommand::GetPluginIds, |r| match r {
            TypedReply::PluginIds(ids) => Some(ids),
            _ => None,
        })
    }
    pub fn fs_read(
        &mut self,
        path: impl Into<PathBuf>,
        max_bytes: Option<usize>,
        offset: Option<u64>,
    ) -> Result<Vec<u8>, Error> {
        self.call(
            PluginCommand::FsRead {
                path: path.into(),
                max_bytes,
                offset,
            },
            |r| match r {
                TypedReply::FsRead(bytes) => Some(bytes),
                _ => None,
            },
        )
    }
    /// Acknowledgement only. Match the optional private ID in permission_result.
    pub fn request_permissions(
        &mut self,
        permissions: Vec<PermissionType>,
        id: Option<String>,
    ) -> Result<(), Error> {
        match self.typed(PluginCommand::RequestPluginPermissions(permissions), id)? {
            TypedReply::Unit(()) => Ok(()),
            _ => Err(Error::Reply("expected permission acknowledgement".into())),
        }
    }
}
#[cfg(test)]
#[path = "unit/host.rs"]
mod tests;
