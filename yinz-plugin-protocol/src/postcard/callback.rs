//! Command admission and the correlated reply on the already negotiated stream.
//! Revision 3 binds configuration callbacks to their binary success type.
//! Typed controls share the v1 actor, grant, permission and dispatch path.
use super::*;
use crate::{reply_model, v1 as v, ReplyModel, TypedReply};
use anyhow::bail;
use serde::{de, Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use std::collections::BTreeMap;
use yinz_types::data::{CommandOrPlugin, CommandType, Event, PaneId, PluginCommand};
use yinz_types::input::actions::{Action, ActionKind};
use Direction::{HostToRunner, RunnerToHost};

fn direct(kind: CommandType) -> bool {
    use CommandType::*;
    matches!(
        kind,
        GetPluginIds
            | GetYinzVersion
            | CommandPalette
            | Subscribe
            | Unsubscribe
            | GetCellPixelSize
            | GetClientTimezone
            | PostMessageTo
            | PostMessageToPlugin
            | StartOrReloadPlugin
            | ReportPanic
            | RequestPluginPermissions
            | SubscribePaneOutput
            | Notify
            | UnblockCliPipeInput
            | BlockCliPipeInput
            | CliPipeOutput
            | MessageToPlugin
            | GrantPluginPermissions
            | ReloadPlugin
            | LoadNewPlugin
            | SetCommands
            | ReplyToCall
            | CallCommand
            | GetUserPluginDir
            | GetPluginAliasConfiguration
            | GetPluginIdsForUrl
            | GetPluginInfo
            | GetPluginIdsForUrlWithConfiguration
            | ListNotifications
            | ResolveNotification
            | TestPlugin
            | CancelPluginTest
            | CheckPlugin
            | SetQuitNotice
            | ReloadPluginByUrl
            | ReadPluginLog
            | GetLocalUtcOffset
            | GetLocalTime
            | PutContextMenuEntry
            | RemoveContextMenuEntry
            | PutStatusSegment
            | RemoveStatusSegment
            | ActivateStatusSegment
    )
}

/// A producer success checked against its originating command.
pub struct Granted {
    model: Model,
    payload: Payload,
}
enum Payload {
    Configuration(CommandType, Box<TypedReply>),
    Control(CommandType, Box<TypedReply>),
    Native(Box<TypedReply>),
    Legacy(v::Json),
}

// A family can opt in only when both native projections exist. The existing
// exhaustive reply_model table remains the authority on each command.
macro_rules! models {
    ($($name:ident),*) => {
        impl Model {
            fn for_kind(kind: CommandType) -> Result<Self> {
                if !direct(kind) {
                    return Ok(Self::Legacy(()));
                }
                match reply_model(&kind) {
                    $(ReplyModel::$name => Ok(Self::$name(())),)*
                    other => bail!("unsupported reply model {other:?} for {kind}"),
                }
            }
        }

        impl CallbackSuccess {
            pub fn typed(self, kind: CommandType) -> Result<TypedReply> {
                let text = match self {
                    Self::Native(origin, reply) => {
                        ensure!(origin == kind, "unexpected reply for {kind}");
                        return Ok(*reply);
                    },
                    Self::Text(text) => text,
                };
                let reply = match Model::for_kind(kind)? {
                    $(Model::$name(()) => TypedReply::$name(
                        serde_json::from_str(&text).context("reading reply")?
                    ),)*
                    Model::Legacy(()) => return crate::decode_typed_reply(&kind, Self::Text(text).raw()?),
                };
                super::callback_shape::check(&reply, &text)?;
                crate::reply_validation::validate(&reply)?;
                Ok(reply)
            }
        }

        impl Granted {
            pub fn new(kind: CommandType, reply: TypedReply) -> Result<Self> {
                let model = Model::for_kind(kind)?;
                ensure!(reply_model(&kind) == reply.model(), "wrong reply model for {kind}");
                let payload = if ConfigCommand::supports(kind) {
                    Payload::Configuration(kind, Box::new(reply))
                } else if Control::covers(kind) {
                    Payload::Control(kind, Box::new(reply))
                } else if model == Model::Legacy(()) {
                    Payload::Legacy(crate::encode_host_reply(&kind, reply)?)
                } else {
                    Payload::Native(Box::new(reply))
                };
                Ok(Self { model, payload })
            }

            #[cfg(feature = "test-support")]
            pub fn raw(&self) -> Result<v::Json> {
                match &self.payload {
                    Payload::Configuration(_, reply) => ConfigSuccess::project(reply)?.raw(),
                    Payload::Control(_, reply) => control_json(reply),
                    Payload::Legacy(value) => Ok(value.clone()),
                    Payload::Native(reply) => match reply.as_ref() {
                        $(TypedReply::$name(value) => serde_json::to_value(value).context("inspect reply"),)*
                        _ => bail!("unsupported reply"),
                    },
                }
            }
        }

        impl Codec {
            pub fn encode_success(&self, id: u64, next: u64, success: Granted) -> Result<Vec<u8>> {
                let Granted { model, payload } = success;
                match payload {
                    Payload::Configuration(kind, reply) => {
                        if let Self::Postcard(n) = self && n.has(3, 3) {
                            let answer = ConfigSuccess::project(&reply)?;
                            n.encode(HostToRunner, &Packet::HostReplyV3(ReplyV3 {
                                exchange_id: id, next_id: next, reply: AnswerV3::Configuration(Box::new(answer))
                            }))
                        } else {
                            self.answer(id, next, model, Ok(crate::encode_host_reply(&kind, *reply)?))
                        }
                    },
                    Payload::Control(kind, reply) => {
                        if let Self::Postcard(n) = self && n.controls()? {
                            let value = Box::new(ControlValue::project(&reply)?);
                            return n.encode(HostToRunner, &Packet::ControlSuccess(ControlSuccess {
                                exchange_id: id, next_id: next, value,
                            }));
                        }
                        self.answer(id, next, model, Ok(crate::encode_host_reply(&kind, *reply)?))
                    },
                    Payload::Legacy(value) => self.answer(id, next, model, Ok(value)),
                    Payload::Native(reply) => match *reply {
                        $(TypedReply::$name(value) => self.answer(id, next, model, Ok(value)),)*
                        _ => bail!("unsupported reply"),
                    },
                }
            }
        }
    };
}
models!(
    Unit,
    String,
    NullableString,
    StringMap,
    NullableSigned,
    Plugins,
    PluginIds,
    PluginInfo,
    PluginCheck,
    CellPixelSize,
    Notifications
);

/// The JSON escape hatch must preserve even an unknown command for a scripted peer.
#[derive(Serialize)]
#[serde(untagged)]
pub enum Request {
    Typed(Box<PluginCommand>),
    Raw(v::Json),
}

impl From<PluginCommand> for Request {
    fn from(command: PluginCommand) -> Self {
        Self::Typed(Box::new(command))
    }
}

pub(super) fn raw_kind(command: &v::Json) -> Option<CommandType> {
    command
        .as_str()
        .or_else(|| command.as_object()?.keys().next().map(String::as_str))?
        .parse()
        .ok()
}

// Bound recursion before a domain deserializer sees a raw SDK tree.
pub(super) fn check_raw_depth(value: &v::Json) -> Result<()> {
    // Each tiled child and SkipConfirm uses two JSON containers. Allow
    // additional command, binding and leaf fields around the recursive part.
    const MAX_RAW_DEPTH: usize = 2 * MAX_DEPTH + 24;
    fn check(v: &v::Json, depth: usize, wrappers: usize) -> Result<()> {
        let wrapper = v.as_object().is_some_and(|fields| {
            fields.len() == 1
                && fields
                    .get("SkipConfirm")
                    .is_some_and(|inner| inner.get("action").is_some() || inner.is_array())
        });
        let wrappers = wrappers + usize::from(wrapper);
        ensure!(wrappers <= MAX_ACTION_WRAPPERS, "action nesting limit");
        ensure!(depth <= MAX_RAW_DEPTH, "raw command nesting limit");
        match v {
            v::Json::Array(items) => items.iter().try_for_each(|v| check(v, depth + 1, wrappers)),
            v::Json::Object(fields) => fields
                .values()
                .try_for_each(|v| check(v, depth + 1, wrappers)),
            _ => Ok(()),
        }
    }
    check(value, 0, 0)
}

pub(super) fn raw_config(value: v::Json) -> Result<PluginCommand> {
    check_raw_depth(&value)?;
    crate::decode_command(value)
}

// JSON containers do not correspond to domain levels. Check the same
// recursive structures as ActionV1 without imposing binary item limits on JSON.
fn check_command_actions(command: &PluginCommand) -> Result<()> {
    let check = |actions: &[Action]| actions.iter().try_for_each(|a| check_action(a).map(|_| ()));
    use PluginCommand::*;
    match command {
        RunAction(action, _) => check_action(action).map(|_| ()),
        RebindKeys { keys_to_rebind, .. } | RebindKeysGuarded { keys_to_rebind, .. } => {
            for (_, _, actions) in keys_to_rebind {
                check(actions)?;
            }
            if let RebindKeysGuarded { expected, .. } = command {
                for (_, bindings) in &expected.keybinds {
                    for (_, actions) in bindings {
                        check(actions)?;
                    }
                }
            }
            Ok(())
        },
        SetContextMenu { items, .. } => items.iter().try_for_each(|item| check(&item.actions)),
        SetInputLayer { layer: Some(layer) } => {
            layer.bindings.iter().try_for_each(|b| check(&b.actions))
        },
        _ => Ok(()),
    }
}

pub(super) fn raw_control(kind: CommandType, value: v::Json) -> Result<PluginCommand> {
    match raw_target(kind, &value)? {
        Some(command) => Ok(command),
        None => crate::decode_command(value),
    }
}

// Check these targets even when sending the original JSON to an older peer.
// Leave other raw calls opaque, including unknown commands for scripted peers.
pub(super) fn raw_target(kind: CommandType, value: &v::Json) -> Result<Option<PluginCommand>> {
    use CommandType::*;
    let check_fields = match kind {
        SwitchSession
        | SwitchSessionDestination
        | WarpPaneToSession
        | WarpPaneFromSession
        | WarpTabToSession
        | WarpTabFromSession
        | AdoptOrphanedPane => true,
        GoToTab
        | RenameTab
        | RenameSession
        | DeleteDeadSession
        | DeleteDeadSessionAndReply
        | GetSessionRun
        | GetSavedGeneration
        | KillSessions
        | KillSessionsAndReply
        | KillConfirmedSessions
        | DeleteConfirmedSession => false,
        _ => return Ok(None),
    };
    // Serde ignores unknown record fields. Reject loss of an owner or a
    // confirmation while allowing omitted v1 defaults to be filled in.
    fn preserved(input: &v::Json, output: &v::Json) -> bool {
        match (input, output) {
            (v::Json::Object(a), v::Json::Object(b)) => a.iter().all(|(key, v)| {
                b.get(key).is_some_and(|o| preserved(v, o))
                    || (key == "tab_incarnation" && v.is_null())
            }),
            _ => input == output,
        }
    }
    let command = PluginCommand::deserialize(value).context("read control target")?;
    validate_target(&command)?;
    if check_fields {
        let projected = serde_json::to_value(&command).context("check session fields")?;
        ensure!(
            preserved(value, &projected),
            "lossy session control conversion"
        );
    }
    Ok(Some(command))
}

impl Model {
    pub(super) fn raw(command: &v::Json) -> Result<Self> {
        match raw_kind(command) {
            Some(kind) => Self::for_kind(kind),
            None => Ok(Self::Legacy(())),
        }
    }
}

/// Local grant state. Keep the published revision 2 Model unchanged.
#[derive(Clone)]
pub enum ExpectedReply {
    Previous(Model),
    Configuration(CommandType),
    Control(CommandType),
}
impl From<&Model> for ExpectedReply {
    fn from(model: &Model) -> Self {
        Self::Previous(model.clone())
    }
}
impl From<&ExpectedReply> for ExpectedReply {
    fn from(expected: &ExpectedReply) -> Self {
        expected.clone()
    }
}

pub enum CallbackSuccess {
    Text(String),
    Native(CommandType, Box<TypedReply>),
}
impl CallbackSuccess {
    pub fn raw(self) -> Result<v::Json> {
        match self {
            Self::Text(text) => v::literal::parse(&text).context("read raw success"),
            Self::Native(kind, reply) => crate::encode_host_reply(&kind, *reply),
        }
    }
}

/// Borrow the application payload until the grant and actor have been checked.
pub struct CommandBody<'a>(Body<'a>);
enum Body<'a> {
    Text(&'a str, Option<Model>),
    V3(RequestV3<'a>),
    Control(Box<Control<'a>>, ControlModel),
}

// Read one tag without allocating an object or traversing nested values into
// a tree. The exact payload is decoded by the selected application codec.
struct CommandTag;
impl<'de> de::Visitor<'de> for CommandTag {
    type Value = CommandType;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a plugin command name or a single tagged command")
    }
    fn visit_str<E: de::Error>(self, name: &str) -> Result<CommandType, E> {
        name.parse().map_err(|_| E::custom("unknown command"))
    }
    fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<CommandType, A::Error> {
        let (kind, _) = map
            .next_entry::<CommandType, de::IgnoredAny>()?
            .ok_or_else(|| de::Error::custom("missing command"))?;
        // The JSON reader requires the object to end here.
        Ok(kind)
    }
}

impl CommandBody<'_> {
    fn decode(self, codec: &Codec) -> Result<PluginCommand> {
        let (text, model, other) = match self.0 {
            Body::Control(command, model) => {
                ensure!(
                    matches!(codec, Codec::Postcard(n) if n.controls()?),
                    "unpaired control"
                );
                return command.decode(model);
            },
            Body::Text(text, model) => (text, model, false),
            Body::V3(RequestV3::Other(c)) => (c.command.0, Some(c.model), true),
            Body::V3(RequestV3::Configuration(c)) => return c.guest(),
        };
        let kind = serde_json::Deserializer::from_str(text)
            .deserialize_any(CommandTag)
            .context("read command tag")?;
        ensure!(
            !other || !ConfigCommand::supports(kind),
            "configuration command requires typed payload"
        );
        let required = Model::for_kind(kind)?;
        ensure!(
            model.as_ref().is_none_or(|m| m == &required),
            "mismatched reply model for {kind}"
        );
        if Control::covers(kind)
            && let Codec::Postcard(n) = codec
        {
            ensure!(!n.controls()?, "expected a typed control request");
        }
        if direct(kind) {
            serde_json::from_str(text).context("decode plugin command")
        } else {
            let value = v::literal::parse(text).context("read legacy command")?;
            if matches!(
                kind,
                CommandType::RunAction
                    | CommandType::RebindKeys
                    | CommandType::RebindKeysGuarded
                    | CommandType::SetContextMenu
                    | CommandType::SetInputLayer
            ) {
                raw_config(value)
            } else {
                raw_control(kind, value)
            }
        }
    }
}

/// Passed to the actor-scoped dispatcher. Decoding includes admission so a
/// caller cannot hand an unchecked command to an effect handler.
pub struct PendingCommand<'a> {
    codec: &'a Codec,
    session: &'a v::Session,
    body: CommandBody<'a>,
}

impl<'a> PendingCommand<'a> {
    pub fn action_completion(&self) -> ActionCompletion<'a> {
        ActionCompletion {
            codec: self.codec,
            worker: self.session.is_worker(),
        }
    }

    pub fn decode(self) -> Result<PluginCommand> {
        let command = self.body.decode(self.codec)?;
        self.codec.admit(self.session, &command)?;
        Ok(command)
    }

    #[cfg(feature = "test-support")]
    pub fn text(&self) -> &str {
        match &self.body.0 {
            Body::Text(text, _) => text,
            Body::V3(RequestV3::Other(c)) => c.command.0,
            Body::V3(RequestV3::Configuration(_)) | Body::Control(..) => "",
        }
    }
}

/// The callback's own delivery path. Only the host knows the resolved
/// layout, originating plugin and SDK visibility at the point of routing.
pub struct ActionCompletion<'a> {
    codec: &'a Codec,
    worker: bool,
}

impl ActionCompletion<'_> {
    pub fn check(
        self,
        action: &Action,
        context: &BTreeMap<String, String>,
        withheld: &[ActionKind],
    ) -> Result<()> {
        check_action(action)?;
        let action = if crate::action_is_withheld(action, withheld) {
            Action::NoOp
        } else {
            action.clone()
        };
        let pane = PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(u32::MAX));
        let event = Box::new(Event::ActionComplete(action, Some(pane), context.clone()));
        // Stage the real guest projection with room for any eventual pane,
        // grant and acting attachment. No bytes are sent during admission.
        let operation = if self.worker {
            v::Operation::WorkerEvent { event }
        } else {
            v::Operation::ParentUpdate { event }
        };
        self.codec
            .encode_host(&v::HostMessage::Call(v::Call {
                exchange_id: u64::MAX,
                generation: u64::MAX,
                actor: Some(v::Actor {
                    id: u32::MAX,
                    generation: Some("ffffffff-ffff-ffff-ffff-ffffffffffff".into()),
                }),
                entry: v::Entry::Restore,
                group: v::Group::Continue,
                operation,
            }))
            .context("ActionComplete exceeds negotiated delivery limits")?;
        Ok(())
    }
}

// Bound amplification before populate_originating_plugin copies the map.
// Only NewTab can copy it an unbounded number of times. Count commands,
// excluding plugin panes, and the outer completion context.
fn check_context_copies(
    action: &Action,
    context: &BTreeMap<String, String>,
    max_bytes: usize,
    max_items: usize,
) -> Result<()> {
    let origins = match action {
        Action::NewTab { initial_panes, .. } => initial_panes
            .iter()
            .flatten()
            .filter(|p| matches!(p, CommandOrPlugin::Command(_)))
            .count(),
        Action::Run { .. } | Action::EditFile { .. } => 1,
        Action::NewBlockingPane { command, .. }
        | Action::NewFloatingPane { command, .. }
        | Action::NewTiledPane { command, .. }
        | Action::NewInPlacePane { command, .. }
        | Action::NewStackedPane { command, .. } => usize::from(command.is_some()),
        _ => 0,
    };
    let copies = origins + 1;
    // Every pair requires at least two length prefixes or JSON delimiters.
    let bytes = context
        .iter()
        .map(|(k, v)| k.len() + v.len() + 2)
        .sum::<usize>();
    ensure!(
        context.len() <= max_items / copies && bytes <= max_bytes / copies,
        "repeated context exceeds ActionComplete delivery limits"
    );
    Ok(())
}

pub enum Response<'a> {
    HostCall(v::HostCall<CommandBody<'a>>),
    Finished(v::Finished),
}

#[derive(Deserialize)]
enum Incoming<'a> {
    HostCall(#[serde(borrow, deserialize_with = "v::object")] v::HostCall<&'a RawValue>),
    Finished(#[serde(deserialize_with = "v::object")] v::Finished),
}
#[derive(Deserialize)]
enum Return<'a> {
    HostReply(#[serde(borrow, deserialize_with = "v::object")] v::HostReply<&'a RawValue>),
}
#[derive(Serialize)]
enum Outgoing<T> {
    HostCall(T),
    HostReply(T),
}

impl Codec {
    /// Both peers perform this check before any side effects. In particular a
    /// new request format cannot assume the peer selected its reply format.
    fn check_pair(&self) -> Result<()> {
        if let Self::Postcard(n) = self {
            ensure!(
                (1..=3).any(|rev| n.has(2, rev) && n.has(3, rev)),
                "no matching HostReply revision"
            );
            ensure!(n.has(4, 1) || n.has(4, 2), "missing Finished");
        }
        Ok(())
    }

    pub fn pending<'a>(
        &'a self,
        session: &'a v::Session,
        body: CommandBody<'a>,
    ) -> PendingCommand<'a> {
        PendingCommand {
            codec: self,
            session,
            body,
        }
    }

    fn admit(&self, session: &v::Session, command: &PluginCommand) -> Result<()> {
        self.check_pair()?;
        use PluginCommand::*;
        let worker = session.is_worker();
        check_command_actions(command)?;
        if matches!(command, Subscribe(_) | Unsubscribe(_)) {
            ensure!(!worker, "workers cannot Subscribe or Unsubscribe");
        }
        let event_id = if worker { 20 } else { 6 };
        if let RunAction(action, context) = command {
            let (bytes, items) = match self {
                Self::Json => (v::MAX_FRAME, usize::MAX),
                Self::Postcard(n) if n.has(event_id, 5) => (v::MAX_FRAME, MAX_ITEMS),
                Self::Postcard(_) => (MAX_JSON, MAX_ITEMS),
            };
            check_context_copies(action, context, bytes, items)?;
        }
        if let Self::Postcard(n) = self {
            let typed = n.typed_events(worker);
            if matches!(command, RunAction(..) | OverrideLayout(..)) {
                ensure!(
                    typed || n.has(event_id, 1) || n.has(event_id, 2),
                    "missing action completion"
                );
                if !n.has(event_id, 5)
                    && let RunAction(action, _) = command
                {
                    // Reject large byte arrays before building the legacy
                    // JSON tree. The host checks the final event after resolution.
                    ensure!(
                        crate::command::action_bytes(&mut action.clone())
                            .is_none_or(|bytes| bytes.len() <= MAX_ITEMS),
                        "action exceeds legacy completion budget"
                    );
                }
            }
            if !typed && let Some(failure) = completion_failure(command) {
                let failure = failure.context("project Postcard completion")?;
                let body = if n.separates_event_tag(worker) {
                    failure
                        .as_object()
                        .and_then(|map| map.values().next())
                        .context("expected a tagged completion")?
                } else {
                    &failure
                };
                let text = lifecycle::opaque(body)
                    .context("request context exceeds Postcard completion budget")?;
                Budget::default()
                    .json(&text, 0)
                    .context("check completion limits")?;
            }
            let available = |id| n.has(id, 1) || n.has(id, 2);
            match command {
                RequestPluginPermissions(_) => ensure!(n.has(9, 1), "missing PermissionResult"),
                Subscribe(_)
                | SubscribePaneOutput(_)
                | CallCommand { .. }
                | RunCommand(..)
                | WebRequest(..)
                | SetTimeout(_)
                | Pick(_)
                | TestPlugin { .. }
                | CancelPluginTest(_) => {
                    ensure!(
                        typed || available(if worker { 20 } else { 6 }),
                        "unsupported event delivery"
                    );
                },
                CommandPalette(_) => ensure!(available(15), "unsupported palette delivery"),
                SetCommands(_) => ensure!(available(14), "unsupported pipe delivery"),
                PostMessageTo(_) => ensure!(n.has(19, 1), "unsupported worker message"),
                _ => {},
            }
        }
        Ok(())
    }

    /// Stage the entire frame and retain the expected model with its grant.
    /// Deferred callers can do this before sending a prerequisite subscription.
    pub fn prepare_callback(
        &self,
        session: &v::Session,
        mut call: v::HostCall<Request>,
        limit: usize,
    ) -> Result<(v::HostCall<ExpectedReply>, Vec<u8>)> {
        self.check_pair()?;
        let codec = FrameCodec::new(limit);
        let kind = match &call.command {
            Request::Typed(c) => Some(CommandType::from(c.as_ref())),
            Request::Raw(value) => raw_kind(value),
        };
        if let Self::Postcard(n) = self
            && let Some(kind) = kind
            && (ConfigCommand::supports(kind) || (Control::covers(kind) && n.controls()?))
        {
            let config = ConfigCommand::supports(kind);
            let command = match call.command {
                Request::Typed(c) => c,
                Request::Raw(value) if config => Box::new(raw_config(value)?),
                Request::Raw(value) => Box::new(raw_control(kind, value)?),
            };
            if config && !n.has(2, 3) {
                // Preflight recursive inputs before the legacy JSON
                // projection. Its serializer cannot safely bound itself.
                ConfigCommand::project(&command)?.check(&mut Budget::default(), 0)?;
                call.command = Request::Typed(command);
            } else {
                self.admit(session, &command)?;
                let actor = call.actor.as_ref();
                let permission = call.permission_id.as_deref();
                let (expected, frame) = if config {
                    (
                        ExpectedReply::Configuration(kind),
                        n.config_call(call.exchange_id, actor, permission, &command)?,
                    )
                } else {
                    (
                        ExpectedReply::Control(kind),
                        n.control(call.exchange_id, actor, permission, &command)?,
                    )
                };
                codec
                    .checked_size(frame.len() - HEADER_LEN)
                    .context("runner frame limit")?;
                return Ok((
                    v::HostCall {
                        exchange_id: call.exchange_id,
                        actor: call.actor,
                        permission_id: call.permission_id,
                        command: expected,
                    },
                    frame,
                ));
            }
        }
        let model = match call.command {
            Request::Typed(command) => {
                self.admit(session, &command)?;
                validate_target(&command)?;
                let kind = CommandType::from(command.as_ref());
                let model = Model::for_kind(kind)?;
                call.command = if direct(kind) {
                    crate::validate_command_native_metadata(&command)?;
                    Request::Typed(command)
                } else {
                    Request::Raw(crate::encode_command(*command)?)
                };
                model
            },
            Request::Raw(ref command) => {
                if let Some(kind) = kind {
                    raw_target(kind, command)?;
                }
                Model::raw(command)?
            },
        };
        let frame = match self {
            Self::Json => codec
                .encode_json(&Outgoing::HostCall(&call))
                .context("encode HostCall")?,
            Self::Postcard(n) => {
                let text = lifecycle::opaque(&call.command)?;
                let frame = n.callback(
                    call.exchange_id,
                    call.actor.as_ref(),
                    call.permission_id.as_deref(),
                    &model,
                    &text,
                )?;
                codec
                    .checked_size(frame.len() - HEADER_LEN)
                    .context("runner frame limit")?;
                frame
            },
        };
        Ok((
            v::HostCall {
                exchange_id: call.exchange_id,
                actor: call.actor,
                permission_id: call.permission_id,
                command: ExpectedReply::Previous(model),
            },
            frame,
        ))
    }

    pub fn decode_response<'a>(&self, payload: &'a [u8]) -> Result<Response<'a>> {
        let (exchange_id, actor, permission_id, body) = match self {
            Self::Json => match serde_json::from_slice(payload).context("decode runner JSON")? {
                Incoming::HostCall(c) => (
                    c.exchange_id,
                    c.actor,
                    c.permission_id,
                    Body::Text(c.command.get().trim(), None),
                ),
                Incoming::Finished(f) => return Ok(Response::Finished(f)),
            },
            Self::Postcard(n) => match n.decode_payload(RunnerToHost, payload)? {
                Packet::ControlCall(c) => {
                    ensure!(n.controls()?, "unpaired control");
                    (
                        c.exchange_id,
                        c.actor.map(|a| a.map(lifecycle::owned)),
                        c.permission_id.map(str::to_owned),
                        Body::Control(c.command, c.model),
                    )
                },
                Packet::HostCallV3(c) => (
                    c.exchange_id,
                    c.actor.map(|a| a.map(lifecycle::owned)),
                    c.permission_id.map(str::to_owned),
                    Body::V3(c.command),
                ),
                Packet::HostCallV2(c) => (
                    c.exchange_id,
                    c.actor.map(|a| a.map(lifecycle::owned)),
                    c.permission_id.map(str::to_owned),
                    Body::Text(c.command.0.trim(), Some(c.model)),
                ),
                Packet::HostCall(c) => {
                    let Data::Json(text) = c.command else {
                        bail!("unsupported command encoding")
                    };
                    (
                        c.exchange_id,
                        c.actor.map(|a| a.map(lifecycle::owned)),
                        c.permission_id.map(str::to_owned),
                        Body::Text(text.0.trim(), None),
                    )
                },
                packet => {
                    let v::RunnerMessage::Finished(f) = lifecycle::runner_message(packet)? else {
                        bail!("expected Finished")
                    };
                    return Ok(Response::Finished(f));
                },
            },
        };
        self.check_pair()?;
        Ok(Response::HostCall(v::HostCall {
            exchange_id,
            actor,
            permission_id,
            command: CommandBody(body),
        }))
    }

    pub fn encode_denial(&self, id: u64, next: u64, error: String) -> Result<Vec<u8>> {
        self.answer::<()>(id, next, Model::Legacy(()), Err(error))
    }

    fn answer<T: Serialize>(
        &self,
        exchange_id: u64,
        next_id: u64,
        model: Model,
        reply: Result<T, String>,
    ) -> Result<Vec<u8>> {
        match self {
            Self::Json => CODEC
                .encode_json(&Outgoing::HostReply(v::HostReply {
                    exchange_id,
                    next_id,
                    reply,
                }))
                .context("encode HostReply"),
            Self::Postcard(n) => n.answer(exchange_id, next_id, model, reply),
        }
    }

    pub fn decode_answer(
        &self,
        payload: &[u8],
        expected: impl Into<ExpectedReply>,
    ) -> Result<v::HostReply<CallbackSuccess>> {
        let expected = expected.into();
        let previous = |success: Success<'_>| -> Result<CallbackSuccess> {
            ensure!(
                matches!(&expected, ExpectedReply::Previous(model) if model == &success.model),
                "mismatched HostReply model"
            );
            Ok(CallbackSuccess::Text(success.value.0.into()))
        };
        let (exchange_id, next_id, reply) = match self {
            Self::Json => {
                let Return::HostReply(r) =
                    serde_json::from_slice(payload).context("expected HostReply")?;
                (
                    r.exchange_id,
                    r.next_id,
                    r.reply.map(|v| CallbackSuccess::Text(v.get().into())),
                )
            },
            Self::Postcard(n) => match n.decode_payload(HostToRunner, payload)? {
                Packet::ControlSuccess(r) => {
                    let ExpectedReply::Control(kind) = expected else {
                        bail!("unexpected control success")
                    };
                    ensure!(n.controls()?, "unpaired control");
                    let reply = r.value.guest()?;
                    ensure!(
                        reply.model() == reply_model(&kind),
                        "mismatched control success for {kind}"
                    );
                    (
                        r.exchange_id,
                        r.next_id,
                        Ok(CallbackSuccess::Native(kind, Box::new(reply))),
                    )
                },
                Packet::HostReply(r) => (
                    r.exchange_id,
                    r.next_id,
                    match r.reply {
                        Reply::Ok(Data::Json(text)) => Ok(CallbackSuccess::Text(text.0.into())),
                        Reply::Ok(_) => bail!("unsupported success encoding"),
                        Reply::Err(e) => Err(e.into()),
                    },
                ),
                Packet::HostReplyV2(r) => (
                    r.exchange_id,
                    r.next_id,
                    match r.reply {
                        Answer::Ok(success) => Ok(previous(success)?),
                        Answer::Err(e) => Err(e.into()),
                    },
                ),
                Packet::HostReplyV3(r) => (
                    r.exchange_id,
                    r.next_id,
                    match r.reply {
                        AnswerV3::Other(Answer::Err(e)) => Err(e.into()),
                        AnswerV3::Other(Answer::Ok(success)) => Ok(previous(success)?),
                        AnswerV3::Configuration(success) => {
                            let ExpectedReply::Configuration(kind) = expected else {
                                bail!("unexpected configuration success")
                            };
                            Ok(CallbackSuccess::Native(
                                kind,
                                Box::new(success.checked(kind)?),
                            ))
                        },
                    },
                ),
                _ => bail!("expected HostReply"),
            },
        };
        ensure!(
            !matches!(reply, Ok(CallbackSuccess::Text(_)))
                || matches!(expected, ExpectedReply::Previous(_)),
            "expected a typed success"
        );
        Ok(v::HostReply {
            exchange_id,
            next_id,
            reply,
        })
    }
}

/// Use the same terminal failure for admission and delivery, including the
/// original SDK token. Only the context contributes variable-size data.
pub fn failure_event(
    web: bool,
    context: std::collections::BTreeMap<String, String>,
) -> Result<v::Json> {
    crate::encode_event(&native_failure_event(web, context))
}

pub fn native_failure_event(
    web: bool,
    context: std::collections::BTreeMap<String, String>,
) -> Event {
    let reason = b"result exceeds Postcard limits".to_vec();
    if web {
        Event::WebRequestResult(400, Default::default(), reason, context)
    } else {
        Event::RunCommandResult(Some(2), vec![], reason, context)
    }
}

fn completion_failure(command: &PluginCommand) -> Option<Result<v::Json>> {
    let (web, context) = match command {
        PluginCommand::RunCommand(_, _, _, context, ..) => (false, context),
        PluginCommand::WebRequest(_, _, _, _, context, ..) => (true, context),
        _ => return None,
    };
    // Even six-byte JSON escapes and the fixed wrapper fit for small maps.
    // Check both the cumulative item and byte limits for larger contexts.
    if context.len() < MAX_ITEMS / 2
        && context
            .iter()
            .map(|(k, v)| k.len() + v.len() + 6)
            .sum::<usize>()
            < (MAX_JSON - 256) / 6
    {
        return None;
    }
    Some(failure_event(web, context.clone()))
}

impl Negotiated {
    // An older peer with neither layout keeps its negotiated JSON callbacks.
    // A partial match must never trigger an implicit downgrade.
    pub(super) fn controls(&self) -> Result<bool> {
        ensure!(
            self.has(21, 1) == self.has(22, 1),
            "incompatible control request and success layouts"
        );
        Ok(self.has(21, 1))
    }

    pub(super) fn control(
        &self,
        exchange_id: u64,
        actor: Option<&Option<v::Actor>>,
        permission_id: Option<&str>,
        command: &PluginCommand,
    ) -> Result<Vec<u8>> {
        let model = ControlModel::expected(CommandType::from(command))?;
        let command = Box::new(Control::from_command(command)?);
        self.encode(
            RunnerToHost,
            &Packet::ControlCall(ControlCall {
                exchange_id,
                actor: actor.map(|a| a.as_ref().map(lifecycle::actor)),
                permission_id,
                model,
                command,
            }),
        )
    }

    pub(super) fn config_call(
        &self,
        exchange_id: u64,
        actor: Option<&Option<v::Actor>>,
        permission_id: Option<&str>,
        command: &PluginCommand,
    ) -> Result<Vec<u8>> {
        self.encode(
            RunnerToHost,
            &Packet::HostCallV3(CallV3 {
                exchange_id,
                actor: actor.map(|a| a.as_ref().map(lifecycle::actor)),
                permission_id,
                command: RequestV3::Configuration(Box::new(ConfigCommand::project(command)?)),
            }),
        )
    }

    pub(super) fn callback(
        &self,
        exchange_id: u64,
        actor: Option<&Option<v::Actor>>,
        permission_id: Option<&str>,
        model: &Model,
        text: &str,
    ) -> Result<Vec<u8>> {
        let actor = actor.map(|a| a.as_ref().map(lifecycle::actor));
        let packet = if self.has(2, 3) {
            Packet::HostCallV3(CallV3 {
                exchange_id,
                actor,
                permission_id,
                command: RequestV3::Other(OtherRequest {
                    model: model.clone(),
                    command: Json(text),
                }),
            })
        } else if self.has(2, 2) {
            Packet::HostCallV2(BoundCall {
                exchange_id,
                actor,
                permission_id,
                model: model.clone(),
                command: Json(text),
            })
        } else {
            Packet::HostCall(HostCall {
                exchange_id,
                actor,
                permission_id,
                command: Data::Json(Json(text)),
            })
        };
        self.encode(RunnerToHost, &packet)
    }

    pub(super) fn answer<T: Serialize>(
        &self,
        exchange_id: u64,
        next_id: u64,
        model: Model,
        reply: Result<T, String>,
    ) -> Result<Vec<u8>> {
        let text;
        let packet = if !self.has(3, 1) {
            let reply = match reply {
                Ok(value) => {
                    text = lifecycle::opaque(&value)?;
                    Answer::Ok(Success {
                        model,
                        value: Json(&text),
                    })
                },
                Err(ref e) => Answer::Err(e),
            };
            if self.has(3, 3) {
                Packet::HostReplyV3(ReplyV3 {
                    exchange_id,
                    next_id,
                    reply: AnswerV3::Other(reply),
                })
            } else {
                Packet::HostReplyV2(BoundReply {
                    exchange_id,
                    next_id,
                    reply,
                })
            }
        } else {
            let reply = match reply {
                Ok(value) => {
                    text = lifecycle::opaque(&value)?;
                    Reply::Ok(Data::Json(Json(&text)))
                },
                Err(ref e) => Reply::Err(e),
            };
            Packet::HostReply(HostReply {
                exchange_id,
                next_id,
                reply,
            })
        };
        self.encode(HostToRunner, &packet)
    }
}

#[cfg(test)]
#[path = "../unit/postcard/callback.rs"]
mod tests;
