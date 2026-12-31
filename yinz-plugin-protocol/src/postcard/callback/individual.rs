//! A callback declares the exact selected return paths. The receiver
//! recomputes them under the initiating session's role before dispatch.
use super::*;
use messages::{command_id, event_id, Body as Message, ERROR, SUCCESS};
use wire::controls::{Direct, DirectValue};
use yinz_types::data::EventType;

// Opaque requests preserve unknown commands for scripted hosts. Known
// commands must use their own path. An invalid direct request can still
// receive a denial, without being eligible for production dispatch.
fn unbound(value: &v::Json) -> bool {
    raw_kind(value).is_none_or(|kind| direct(kind) && PluginCommand::deserialize(value).is_err())
}

pub(in crate::postcard) fn individual_raw(value: v::Json) -> Result<Request> {
    if unbound(&value) {
        return Ok(Request::Raw(value));
    }
    let kind = raw_kind(&value).context("missing command")?;
    let command = if Control::covers(kind) {
        raw_control(kind, value)?
    } else if direct(kind) {
        crate::decode_command(value)?
    } else {
        raw_command(value)?
    };
    Ok(command.into())
}

impl RequestBody<'_> {
    pub(in crate::postcard) fn command(self) -> Result<PluginCommand> {
        let command = match self {
            Self::Control(c) => (*c).guest()?,
            Self::Configuration(c) => c.guest()?,
            Self::Service(c) => c.guest()?,
            Self::Direct(c) => (*c).guest()?,
        };
        validate_target(&command)?;
        crate::validate_command_native_metadata(&command)?;
        Ok(command)
    }
}

impl SuccessBody<'_> {
    pub(in crate::postcard) fn reply(self, kind: CommandType) -> Result<TypedReply> {
        let reply = match self {
            Self::Control(c) => c.guest()?,
            Self::Configuration(c) => c.checked(kind)?,
            Self::Service(c) => c.guest()?.1,
            Self::Direct(c) => (*c).guest()?,
        };
        ensure!(
            reply.model() == reply_model(&kind),
            "wrong success for {kind}"
        );
        crate::reply_validation::validate(&reply)?;
        Ok(reply)
    }
}

impl Negotiated {
    pub(in crate::postcard) fn completions(
        &self,
        command: &PluginCommand,
        worker: bool,
    ) -> Result<Vec<(u16, u16)>> {
        use EventType as E;
        use PluginCommand::*;
        let mut ids = Vec::new();
        let mut event = |kind| ids.push(event_id(kind, worker));
        match command {
            Subscribe(events) => events.iter().copied().for_each(event),
            SubscribePaneOutput(_) => event(E::PaneOutput),
            ListClients => event(E::ListClients),
            RunAction(action, _) => {
                event(E::ActionComplete);
                if matches!(action, Action::EditFile { .. }) {
                    event(E::EditPaneOpened);
                    event(E::EditPaneExited);
                } else if pane_origins(action) != 0 {
                    event(E::CommandPaneOpened);
                    event(E::CommandPaneExited);
                }
            },
            OverrideLayout(..) => event(E::ActionComplete),
            RunCommand(.., stream) => {
                event(E::RunCommandResult);
                if *stream == Some(true) {
                    event(E::RunCommandOutput)
                }
            },
            WebRequest(_, _, _, _, _, stream, _) => {
                event(E::WebRequestResult);
                if stream.is_some() {
                    event(E::WebRequestStreamChunk)
                }
            },
            CancelWebRequest(_) => event(E::WebRequestStreamChunk),
            DataWatch { .. } => event(E::PluginDataChanged),
            SetTimeout(_) => event(E::Timer),
            Pick(PickCommand::Start { .. } | PickCommand::Cancel { .. }) => event(E::PickResult),
            CallCommand { .. }
            | TestPlugin { .. }
            | CancelPluginTest(_)
            | AgentControl { .. }
            | AgentView { .. } => event(E::CustomMessage),
            // The host checks the parent's selection for cross-pipe delivery.
            PostMessageToPlugin(_) if !worker => event(E::CustomMessage),
            InterceptKeyPresses if !worker => event(E::InterceptedKeyPress),
            ScanHostFolder(_) => event(E::FileSystemUpdate),
            ChangeHostFolder(_) => {
                event(E::HostFolderChanged);
                event(E::FailedToChangeHostFolder);
            },
            WatchFilesystem => {
                event(E::FileSystemCreate);
                event(E::FileSystemRead);
                event(E::FileSystemUpdate);
                event(E::FileSystemDelete);
            },
            // The private FIFO completes requests even without a public broadcast.
            RequestPluginPermissions(_) => ids.push(9),
            OpenCommandPane(..)
            | OpenCommandPaneFloating(..)
            | OpenCommandPaneOverlay(..)
            | OpenCommandPaneInPlace(..)
            | OpenCommandPaneBackground(..)
            | OpenCommandPaneNearPlugin(..)
            | OpenCommandPaneInGitCheckoutNearPlugin(..)
            | OpenCommandPaneFloatingNearPlugin(..)
            | OpenCommandPaneInPlaceOfPlugin(..)
            | OpenCommandPaneInNewTab(..)
            | OpenCommandPaneInPlaceOfPaneId(..)
            | SpawnAgent { .. } => {
                event(E::CommandPaneOpened);
                event(E::CommandPaneExited);
            },
            // A plain rerun keeps the held command's origin, if any.
            RerunCommandPane(_) => {},
            RestartAgentPane { .. } | RunCommandInPane { .. } => {
                event(E::CommandPaneReRun);
                event(E::CommandPaneExited);
            },
            OpenFile(..)
            | OpenFileFloating(..)
            | OpenFileInPlace(..)
            | OpenFileNearPlugin(..)
            | OpenFileFloatingNearPlugin(..)
            | OpenFileInPlaceOfPlugin(..)
            | OpenEditorPaneInNewTab(..)
            | OpenEditPaneInPlaceOfPaneId(..)
            | EditLayout { .. } => {
                event(E::EditPaneOpened);
                event(E::EditPaneExited);
            },
            HttpSection { .. } => ids.push(16),
            CommandPalette(_) => ids.push(15),
            SetCommands(_) => ids.push(14),
            PostMessageTo(_) => ids.push(19),
            _ => {},
        }
        ids.sort_unstable();
        ids.into_iter().map(|id| self.selected(id)).collect()
    }

    pub(super) fn pair(&self, kind: CommandType) -> Result<[(u16, u16); 2]> {
        let id = command_id(kind);
        self.selected(id)?;
        self.check_terminal(id)?;
        Ok([self.selected(id + SUCCESS)?, self.selected(id + ERROR)?])
    }

    pub(in crate::postcard) fn check_paths(&self, packet: &Packet<'_>) -> Result<()> {
        let Packet::Individual(message) = packet else {
            return Ok(());
        };
        match &message.body {
            Message::Raw(_, text) => {
                self.raw_paths()?;
                ensure!(
                    unbound(&v::literal::parse(text.0)?),
                    "known command on raw path"
                );
            },
            Message::RawSuccess(..) | Message::RawError(..) => self.raw_paths()?,
            Message::Register(h, _) => {
                ensure!(
                    self.pair(CommandType::RegisterAgentProvider)? == [h.success, h.error],
                    "mismatched callback paths for RegisterAgentProvider"
                );
            },
            Message::Command(kind, h, _) => {
                ensure!(
                    self.pair(*kind)? == [h.success, h.error],
                    "mismatched callback paths for {kind}"
                );
                for &(id, revision) in &h.completions {
                    ensure!(self.has(id, revision), "unavailable completion for {kind}");
                }
            },
            Message::Success(kind, ..)
            | Message::Providers(kind, ..)
            | Message::Error(kind, ..) => {
                self.pair(*kind)?;
            },
            _ => {},
        }
        Ok(())
    }

    pub(in crate::postcard) fn raw_request(
        &self,
        exchange_id: u64,
        actor: Option<&Option<v::Actor>>,
        permission_id: Option<&str>,
        value: &v::Json,
    ) -> Result<Vec<u8>> {
        let header = RequestHeader {
            exchange_id,
            actor: actor.map(|a| a.as_ref().map(lifecycle::actor)),
            permission_id,
            success: self.selected(41)?,
            error: self.selected(42)?,
            completions: vec![],
        };
        self.message(40, Message::Raw(header, Json(&lifecycle::opaque(value)?)))
    }

    pub(in crate::postcard) fn request(
        &self,
        exchange_id: u64,
        actor: Option<&Option<v::Actor>>,
        permission_id: Option<&str>,
        command: &PluginCommand,
        worker: bool,
    ) -> Result<Vec<u8>> {
        let kind = CommandType::from(command);
        let [success, error] = self.pair(kind)?;
        let header = RequestHeader {
            exchange_id,
            actor: actor.map(|a| a.as_ref().map(lifecycle::actor)),
            permission_id,
            success,
            error,
            completions: self.completions(command, worker)?,
        };
        if let PluginCommand::RegisterAgentProvider(provider) = command
            && self.registers_environment()
        {
            let provider = Box::new(AgentProviderV2::project(provider)?);
            return self.message(command_id(kind), Message::Register(header, provider));
        }
        let request = if direct(kind) {
            crate::validate_command_native_metadata(command)?;
            RequestBody::Direct(Box::new(Direct::project(command)?))
        } else if Control::covers(kind) {
            RequestBody::Control(Box::new(Control::from_command(command)?))
        } else if ConfigCommand::supports(kind) {
            RequestBody::Configuration(Box::new(ConfigCommand::project(command)?))
        } else {
            RequestBody::Service(Box::new(ServiceCommand::project(command)?))
        };
        self.message(command_id(kind), Message::Command(kind, header, request))
    }

    pub(super) fn success(
        &self,
        id: u64,
        next: u64,
        kind: CommandType,
        reply: &TypedReply,
    ) -> Result<Vec<u8>> {
        self.pair(kind)?;
        let command = command_id(kind);
        let header = ReplyHeader {
            exchange_id: id,
            next_id: next,
            command,
        };
        if let TypedReply::AgentProviders(list) = reply
            && self.has(command + SUCCESS, 2)
        {
            let list = Vec::project(list)?;
            return self.message(command + SUCCESS, Message::Providers(kind, header, list));
        }
        let body = if direct(kind) {
            SuccessBody::Direct(Box::new(DirectValue::project(reply)?))
        } else if Control::covers(kind) {
            SuccessBody::Control(Box::new(ControlValue::project(reply)?))
        } else if ConfigCommand::supports(kind) {
            SuccessBody::Configuration(Box::new(ConfigSuccess::project(reply)?))
        } else {
            SuccessBody::Service(Box::new(ServiceSuccess::project(kind, reply)?))
        };
        self.message(command + SUCCESS, Message::Success(kind, header, body))
    }

    pub(super) fn denial(
        &self,
        id: u64,
        next: u64,
        kind: CommandType,
        error: &str,
    ) -> Result<Vec<u8>> {
        self.pair(kind)?;
        let command = command_id(kind);
        let header = ReplyHeader {
            exchange_id: id,
            next_id: next,
            command,
        };
        self.message(command + ERROR, Message::Error(kind, header, error))
    }
}
