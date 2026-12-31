//! Command admission and the correlated reply on the already negotiated stream.
//! Revision 3 binds configuration callbacks to their binary success type.
//! Revision 4 binds service requests to command-specific binary replies.
//! Typed controls share the v1 actor, grant, permission and dispatch path.
use super::*;
mod individual;
use crate::{reply_model, v1 as v, ReplyModel, TypedReply};
use anyhow::bail;
pub(super) use individual::individual_raw;
use messages::Body as MessageBody;
use serde::{de, Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use std::collections::BTreeMap;
use yinz_types::data::{
    CommandOrPlugin, CommandType, Event, PaneId, PluginCommand, AGENT_PANE_CONTEXT,
    COMMAND_OUTPUT_CHUNK_BYTES, MAX_WEB_STREAM_CHUNK_BYTES,
};
use yinz_types::input::actions::{Action, ActionKind};
use yinz_types::pick::{PickCommand, PickResult};
use yinz_types::plugin_data::DataWatchHandle;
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
    kind: CommandType,
    model: Model,
    payload: Payload,
}
enum Payload {
    Configuration(CommandType, Box<TypedReply>),
    Control(CommandType, Box<TypedReply>),
    Service(CommandType, Box<TypedReply>),
    Native(Box<TypedReply>),
    Legacy(v::Json),
}

// A family can opt in only when both native projections exist. The existing
// exhaustive reply_model table remains the authority on each command.
macro_rules! models {
    ($($name:ident),*) => {
        impl Model {
            pub(super) fn for_kind(kind: CommandType) -> Result<Self> {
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
                } else if ServiceCommand::supports(kind) {
                    // These paths can contain native bytes. Keep the producer's
                    // v1 guest diagnostic before the dispatch scope is released.
                    let path = match &reply {
                        TypedReply::Pick(Some(request)) => Some(&request.cwd),
                        TypedReply::ProjectConfig(snapshot) => Some(&snapshot.root),
                        _ => None,
                    };
                    if let Some(path) = path {
                        path.to_str().context("path contains invalid UTF-8 characters")
                            .context("yinz's answer could not be serialized")?;
                    }
                    Payload::Service(kind, Box::new(reply))
                } else if model == Model::Legacy(()) {
                    Payload::Legacy(crate::encode_host_reply(&kind, reply)?)
                } else {
                    Payload::Native(Box::new(reply))
                };
                Ok(Self { kind, model, payload })
            }

            #[cfg(feature = "test-support")]
            pub fn raw(&self) -> Result<v::Json> {
                match &self.payload {
                    Payload::Configuration(_, reply) => ConfigSuccess::project(reply)?.raw(),
                    Payload::Control(_, reply) => control_json(reply),
                    Payload::Service(kind, reply) => ServiceSuccess::project(*kind, reply)?.raw(),
                    Payload::Legacy(value) => Ok(value.clone()),
                    Payload::Native(reply) => match reply.as_ref() {
                        $(TypedReply::$name(value) => serde_json::to_value(value).context("inspect reply"),)*
                        _ => bail!("unsupported reply"),
                    },
                }
            }
        }

        impl Granted {
            /// Omit environment templates for a JSON runner that never announced them.
            pub fn for_runner(mut self, codec: &Codec, ready: &v::Ready) -> Self {
                if !crate::provider_environment::reads_environment(codec, ready)
                    && let Payload::Service(_, reply) = &mut self.payload
                {
                    crate::provider_environment::omit_from_reply(reply);
                }
                self
            }
        }

        impl Codec {
            pub fn encode_success(&self, id: u64, next: u64, success: Granted) -> Result<Vec<u8>> {
                let Granted { kind, model, payload } = success;
                if let Self::Postcard(n)=self && n.individual() {
                    let reply = match &payload {
                        Payload::Configuration(_,r)|Payload::Control(_,r)|Payload::Service(_,r)|Payload::Native(r)=>r,
                        Payload::Legacy(_)=>bail!("missing native success"),
                    };
                    return n.success(id,next,kind,reply)
                }
                match payload {
                    Payload::Configuration(kind, reply) => {
                        if let Self::Postcard(n) = self && n.at_least(3, 3) {
                            let answer = ConfigSuccess::project(&reply)?;
                            n.previous_answer(id, next, AnswerV3::Configuration(Box::new(answer)))
                        } else {
                            self.answer(id, next, model, Ok(crate::encode_host_reply(&kind, *reply)?))
                        }
                    },
                    Payload::Service(kind, mut reply) => {
                        if let Self::Postcard(n) = self && n.at_least(3, 4) {
                            if n.has(3, 5) && let TypedReply::AgentProviders(list) = reply.as_ref() {
                                return n.encode(HostToRunner, &Packet::HostReplyV5(ReplyV5 {
                                    exchange_id: id, next_id: next, reply: AnswerV5::project(kind, list)?
                                }));
                            }
                            let answer = ServiceSuccess::project(kind, &reply)?;
                            n.service_answer(id, next, AnswerV4::Service(Box::new(answer)))
                        } else {
                            if matches!(self, Self::Postcard(_)) {
                                crate::provider_environment::omit_from_reply(&mut reply);
                            }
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

fn raw_command(value: v::Json) -> Result<PluginCommand> {
    check_raw_command(&value)?;
    crate::decode_command(value)
}

pub(super) fn check_raw_command(value: &v::Json) -> Result<()> {
    check_raw_depth(value)?;
    check_launch_fields(value)
}

// Serde normally ignores new struct fields. A future execution target
// must never silently turn into a local launch on an older projection.
// AgentSpawnSpec itself already denies unknown fields.
fn check_launch_fields(value: &v::Json) -> Result<()> {
    let allowed: &[&str] = match raw_kind(value) {
        Some(CommandType::SpawnAgent) => &[
            "spec",
            "source_directory",
            "cwd",
            "name",
            "context",
            "start_suppressed",
        ],
        Some(CommandType::RestartAgentPane) => &["pane_id", "prompt", "session", "context"],
        _ => return Ok(()),
    };
    if let Some(fields) = value
        .as_object()
        .and_then(|m| m.values().next())
        .and_then(v::Json::as_object)
    {
        for key in fields.keys() {
            ensure!(
                allowed.contains(&key.as_str()),
                "unrecognized launch field {key}"
            );
        }
    }
    Ok(())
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

// Check known controls without changing the JSON sent to older or scripted peers.
pub(super) fn raw_target(kind: CommandType, value: &v::Json) -> Result<()> {
    use CommandType::*;
    // These payloads have no structural target checks. Leave compact bytes
    // and literal metadata opaque until the host decodes the actual command.
    if !Control::covers(kind) || matches!(kind, Write | WriteToPaneId | SetPaneMetadata) {
        return Ok(());
    }
    validate_target(&raw_control(kind, value.clone())?)
}

pub(super) fn raw_control(kind: CommandType, value: v::Json) -> Result<PluginCommand> {
    use CommandType::*;
    if !matches!(
        kind,
        SwitchSession
            | SwitchSessionDestination
            | WarpPaneToSession
            | WarpPaneFromSession
            | WarpTabToSession
            | WarpTabFromSession
            | AdoptOrphanedPane
    ) {
        return crate::decode_command(value);
    }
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
    let command = PluginCommand::deserialize(&value).context("read control target")?;
    let projected = serde_json::to_value(&command).context("check session fields")?;
    ensure!(
        preserved(&value, &projected),
        "lossy session control conversion"
    );
    Ok(command)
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
    Raw,
    Individual(CommandType),
    Previous(Model),
    Configuration(CommandType),
    Control(CommandType),
    Service(CommandType),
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
    Raw(&'a str),
    Individual(CommandType, Vec<(u16, u16)>, RequestBody<'a>),
    Text(&'a str, Option<Model>),
    V3(RequestV3<'a>),
    Control(Box<Control<'a>>, ControlModel),
    V4(RequestV4<'a>),
    /// Completion paths belong to the individual message only.
    Register(Vec<(u16, u16)>, Box<AgentProviderV2<'a>>),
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
    pub fn origin(&self) -> Option<CommandType> {
        match self.0 {
            Body::Individual(kind, ..) => Some(kind),
            Body::Register(..) => Some(CommandType::RegisterAgentProvider),
            _ => None,
        }
    }
    fn decode(self, codec: &Codec, worker: bool) -> Result<PluginCommand> {
        let v4 = matches!(self.0, Body::V4(_));
        let (text, model, other) = match self.0 {
            Body::Raw(text) => {
                let kind = serde_json::Deserializer::from_str(text)
                    .deserialize_any(CommandTag)
                    .context("read raw command tag")?;
                bail!("malformed or unbound raw request for {kind}")
            },
            Body::Individual(kind, paths, body) => {
                let Codec::Postcard(n) = codec else {
                    bail!("expected Postcard")
                };
                let command = body.command()?;
                ensure!(kind == CommandType::from(&command), "wrong command ID");
                ensure!(
                    paths == n.completions(&command, worker)?,
                    "wrong completion paths"
                );
                return Ok(command);
            },
            Body::Register(paths, provider) => {
                ensure!(paths.is_empty(), "wrong completion paths");
                return Ok(PluginCommand::RegisterAgentProvider((*provider).guest()?));
            },
            Body::Control(command, model) => {
                ensure!(
                    matches!(codec, Codec::Postcard(n) if n.controls()?),
                    "unpaired control"
                );
                return command.decode(model);
            },
            Body::Text(text, model) => (text, model, false),
            Body::V3(RequestV3::Other(c)) | Body::V4(RequestV4::Previous(RequestV3::Other(c))) => {
                (c.command.0, Some(c.model), true)
            },
            Body::V3(RequestV3::Configuration(c))
            | Body::V4(RequestV4::Previous(RequestV3::Configuration(c))) => return c.guest(),
            Body::V4(RequestV4::Service(c)) => return c.guest(),
        };
        let kind = serde_json::Deserializer::from_str(text)
            .deserialize_any(CommandTag)
            .context("read command tag")?;
        ensure!(
            !other || !ConfigCommand::supports(kind),
            "configuration command requires typed payload"
        );
        ensure!(
            !v4 || !ServiceCommand::supports(kind),
            "service command requires typed payload"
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
            if ServiceCommand::supports(kind)
                || matches!(
                    kind,
                    CommandType::RunAction
                        | CommandType::RebindKeys
                        | CommandType::RebindKeysGuarded
                        | CommandType::SetContextMenu
                        | CommandType::SetInputLayer
                )
            {
                raw_command(value)
            } else {
                let command = raw_control(kind, value)?;
                validate_target(&command)?;
                Ok(command)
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
        let command = self.body.decode(self.codec, self.session.is_worker())?;
        self.codec.admit(self.session, &command)?;
        Ok(command)
    }

    #[cfg(feature = "test-support")]
    pub fn text(&self) -> &str {
        match &self.body.0 {
            Body::Raw(text) | Body::Text(text, _) => text,
            Body::V3(RequestV3::Other(c)) | Body::V4(RequestV4::Previous(RequestV3::Other(c))) => {
                c.command.0
            },
            Body::Individual(..)
            | Body::V3(RequestV3::Configuration(_))
            | Body::V4(_)
            | Body::Register(..)
            | Body::Control(..) => "",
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
        self.check_event(Event::ActionComplete(action, Some(pane), context.clone()))
            .context("ActionComplete exceeds negotiated delivery limits")
    }

    pub fn check_watch(&self, handle: &DataWatchHandle) -> Result<()> {
        if matches!(self.codec, Codec::Json) {
            return Ok(());
        }
        let reply = Granted::new(
            CommandType::DataWatch,
            TypedReply::DataWatch(handle.clone()),
        )?;
        self.codec
            .encode_success(u64::MAX, u64::MAX, reply)
            .context("initial DataWatch reply exceeds negotiated limits")?;
        self.check_event(Event::PluginDataChanged {
            watch_id: handle.watch_id,
            truncated: handle.rows.truncated,
            rows: handle.rows.clone(),
        })
        .context("initial PluginDataChanged exceeds negotiated limits")
    }

    fn check_event(&self, event: Event) -> Result<()> {
        let event = Box::new(event);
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
            .context("stage negotiated event")?;
        Ok(())
    }
}

// Mirror Action::populate_originating_plugin for both delivery and size checks.
fn pane_origins(action: &Action) -> usize {
    match action {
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
    let copies = pane_origins(action) + 1;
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
            if n.individual() {
                return n.check_terminal(30);
            }
            ensure!(
                (1..=5).any(|rev| n.has(2, rev) && n.has(3, rev)),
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
        check_filters(command)?;
        if matches!(command, Subscribe(_) | Unsubscribe(_)) {
            ensure!(!worker, "workers cannot Subscribe or Unsubscribe");
        }
        let event_id = if worker { 20 } else { 6 };
        if let RunAction(action, context) = command {
            let (bytes, items) = match self {
                Self::Json => (v::MAX_FRAME, usize::MAX),
                Self::Postcard(n) if n.typed_actions(worker) => (v::MAX_FRAME, MAX_ITEMS),
                Self::Postcard(_) => (MAX_JSON, MAX_ITEMS),
            };
            check_context_copies(action, context, bytes, items)?;
        }
        if let Self::Postcard(n) = self {
            ensure!(
                !registers_environment(command) || n.registers_environment(),
                LOST_ENVIRONMENT
            );
            if n.individual() {
                n.pair(command.into())?;
                n.completions(command, worker)?;
            }
            let typed = n.typed_events(worker);
            if matches!(command, RunAction(..) | OverrideLayout(..)) {
                ensure!(
                    typed || n.has(event_id, 1) || n.has(event_id, 2),
                    "missing action completion"
                );
                if !n.typed_actions(worker)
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
            ActionCompletion {
                codec: self,
                worker,
            }
            .check_service(command)
            .context("request exceeds Postcard completion budget")?;
            let available = |id| n.has(id, 1) || n.has(id, 2);
            match command {
                RequestPluginPermissions(_) => ensure!(n.has(9, 1), "missing PermissionResult"),
                Subscribe(_)
                | SubscribePaneOutput(_)
                | CallCommand { .. }
                | ScanHostFolder(_)
                | ChangeHostFolder(_)
                | WatchFilesystem
                | AgentControl { .. }
                | AgentView { .. }
                | DataWatch { .. }
                | SpawnAgent { .. }
                | RestartAgentPane { .. }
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
                HttpSection { .. } => ensure!(available(16), "unsupported web delivery"),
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
        if let Self::Postcard(n) = self
            && n.individual()
        {
            let command = match call.command {
                Request::Raw(value) => individual_raw(value)?,
                typed => typed,
            };
            let actor = call.actor.as_ref();
            let permission = call.permission_id.as_deref();
            let (expected, frame) = match command {
                Request::Raw(value) => (
                    ExpectedReply::Raw,
                    n.raw_request(call.exchange_id, actor, permission, &value)?,
                ),
                Request::Typed(command) => {
                    self.admit(session, &command)?;
                    let kind = CommandType::from(command.as_ref());
                    (
                        ExpectedReply::Individual(kind),
                        n.request(
                            call.exchange_id,
                            actor,
                            permission,
                            &command,
                            session.is_worker(),
                        )?,
                    )
                },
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
        let kind = match &call.command {
            Request::Typed(c) => Some(CommandType::from(c.as_ref())),
            Request::Raw(value) => raw_kind(value),
        };
        if let Self::Postcard(n) = self
            && let Some(kind) = kind
            && (ConfigCommand::supports(kind)
                || ServiceCommand::supports(kind)
                || (Control::covers(kind) && n.controls()?))
        {
            let control = Control::covers(kind);
            let command = match call.command {
                Request::Typed(c) => c,
                Request::Raw(value) if control => Box::new(raw_control(kind, value)?),
                Request::Raw(value) => Box::new(raw_command(value)?),
            };
            if control || n.typed_call_supported(kind) {
                self.admit(session, &command)?;
                let actor = call.actor.as_ref();
                let permission = call.permission_id.as_deref();
                let (expected, frame) = if control {
                    (
                        ExpectedReply::Control(kind),
                        n.control(call.exchange_id, actor, permission, &command)?,
                    )
                } else {
                    let expected = if ConfigCommand::supports(kind) {
                        ExpectedReply::Configuration(kind)
                    } else {
                        ExpectedReply::Service(kind)
                    };
                    (
                        expected,
                        n.typed_call(call.exchange_id, actor, permission, &command)?,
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
            // Bound recursion before entering the legacy serializer.
            if ConfigCommand::supports(kind) {
                ConfigCommand::project(&command)?.check(&mut Budget::default(), 0)?;
            }
            call.command = Request::Typed(command);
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
                check_launch_fields(command)?;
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
                Packet::Individual(m) => match m.body {
                    MessageBody::Finished(f) => {
                        let v::RunnerMessage::Finished(f) =
                            lifecycle::runner_message(Packet::FinishedV2(f))?
                        else {
                            bail!("expected Finished")
                        };
                        return Ok(Response::Finished(f));
                    },
                    MessageBody::Raw(h, text) => (
                        h.exchange_id,
                        h.actor.map(|a| a.map(lifecycle::owned)),
                        h.permission_id.map(str::to_owned),
                        Body::Raw(text.0),
                    ),
                    MessageBody::Command(kind, h, body) => (
                        h.exchange_id,
                        h.actor.map(|a| a.map(lifecycle::owned)),
                        h.permission_id.map(str::to_owned),
                        Body::Individual(kind, h.completions, body),
                    ),
                    MessageBody::Register(h, provider) => (
                        h.exchange_id,
                        h.actor.map(|a| a.map(lifecycle::owned)),
                        h.permission_id.map(str::to_owned),
                        Body::Register(h.completions, provider),
                    ),
                    _ => bail!("expected runner response"),
                },
                Packet::ControlCall(c) => {
                    ensure!(n.controls()?, "unpaired control");
                    (
                        c.exchange_id,
                        c.actor.map(|a| a.map(lifecycle::owned)),
                        c.permission_id.map(str::to_owned),
                        Body::Control(c.command, c.model),
                    )
                },
                Packet::HostCallV5(c) => (
                    c.exchange_id,
                    c.actor.map(|a| a.map(lifecycle::owned)),
                    c.permission_id.map(str::to_owned),
                    match c.command.checked()? {
                        RequestV5::Previous(command) => Body::V4(command),
                        RequestV5::RegisterAgentProvider(p) => Body::Register(vec![], p),
                    },
                ),
                Packet::HostCallV4(c) => (
                    c.exchange_id,
                    c.actor.map(|a| a.map(lifecycle::owned)),
                    c.permission_id.map(str::to_owned),
                    Body::V4(c.command),
                ),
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

    /// Scripted peers can answer an opaque command. The production host
    /// always rejects this request before invoking a command handler.
    pub fn encode_raw_success(&self, id: u64, next: u64, value: &v::Json) -> Result<Vec<u8>> {
        let Self::Postcard(n) = self else {
            bail!("expected Postcard")
        };
        n.raw_paths()?;
        n.message(
            41,
            MessageBody::RawSuccess(
                ReplyHeader {
                    exchange_id: id,
                    next_id: next,
                    command: 40,
                },
                Json(&lifecycle::opaque(value)?),
            ),
        )
    }

    pub fn encode_denial_for(
        &self,
        origin: Option<CommandType>,
        id: u64,
        next: u64,
        error: String,
    ) -> Result<Vec<u8>> {
        if let Self::Postcard(n) = self
            && n.individual()
        {
            if let Some(kind) = origin {
                return n.denial(id, next, kind, &error);
            }
            n.raw_paths()?;
            return n.message(
                42,
                MessageBody::RawError(
                    ReplyHeader {
                        exchange_id: id,
                        next_id: next,
                        command: 40,
                    },
                    &error,
                ),
            );
        }
        self.encode_denial(id, next, error)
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
            Self::Postcard(n) => match previous_reply(n.decode_payload(HostToRunner, payload)?)? {
                Packet::HostReplyV5(r) => {
                    let (kind, list) = match r.reply {
                        AnswerV5::RegisterAgentProvider(l) => {
                            (CommandType::RegisterAgentProvider, l)
                        },
                        AnswerV5::GetAgentProviders(l) => (CommandType::GetAgentProviders, l),
                        AnswerV5::Previous(_) => bail!("expected a provider list"),
                    };
                    ensure!(
                        matches!(expected, ExpectedReply::Service(k) if k == kind),
                        "unexpected provider list for {kind}"
                    );
                    (
                        r.exchange_id,
                        r.next_id,
                        Ok(CallbackSuccess::Native(
                            kind,
                            Box::new(provider_success(list)?),
                        )),
                    )
                },
                Packet::Individual(m) => {
                    if matches!(expected, ExpectedReply::Raw) {
                        let (h, reply) = match m.body {
                            MessageBody::RawSuccess(h, json) => {
                                (h, Ok(CallbackSuccess::Text(json.0.into())))
                            },
                            MessageBody::RawError(h, error) => (h, Err(error.into())),
                            _ => bail!("wrong raw reply"),
                        };
                        return Ok(v::HostReply {
                            exchange_id: h.exchange_id,
                            next_id: h.next_id,
                            reply,
                        });
                    }
                    let ExpectedReply::Individual(origin) = expected else {
                        bail!("missing expected command")
                    };
                    n.pair(origin)?;
                    match m.body {
                        MessageBody::Success(kind, h, body) if kind == origin => (
                            h.exchange_id,
                            h.next_id,
                            Ok(CallbackSuccess::Native(kind, Box::new(body.reply(kind)?))),
                        ),
                        MessageBody::Providers(kind, h, list) if kind == origin => (
                            h.exchange_id,
                            h.next_id,
                            Ok(CallbackSuccess::Native(
                                kind,
                                Box::new(provider_success(list)?),
                            )),
                        ),
                        MessageBody::Error(kind, h, error) if kind == origin => {
                            (h.exchange_id, h.next_id, Err(error.into()))
                        },
                        _ => bail!("wrong answer for {origin}"),
                    }
                },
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
                Packet::HostReplyV4(ReplyV4 {
                    exchange_id,
                    next_id,
                    reply: AnswerV4::Service(success),
                }) => {
                    let (kind, reply) = success.guest()?;
                    ensure!(
                        matches!(expected, ExpectedReply::Service(k) if k == kind),
                        "unexpected service success for {kind}"
                    );
                    (
                        exchange_id,
                        next_id,
                        Ok(CallbackSuccess::Native(kind, Box::new(reply))),
                    )
                },
                Packet::HostReplyV4(ReplyV4 {
                    exchange_id,
                    next_id,
                    reply: AnswerV4::Previous(reply),
                })
                | Packet::HostReplyV3(ReplyV3 {
                    exchange_id,
                    next_id,
                    reply,
                }) => (
                    exchange_id,
                    next_id,
                    match reply {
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

/// Unwrap a revision 5 reply that carries an earlier declaration.
fn previous_reply(packet: Packet<'_>) -> Result<Packet<'_>> {
    let Packet::HostReplyV5(r) = packet else {
        return Ok(packet);
    };
    Ok(match r.reply.checked()? {
        AnswerV5::Previous(reply) => Packet::HostReplyV4(ReplyV4 {
            exchange_id: r.exchange_id,
            next_id: r.next_id,
            reply,
        }),
        reply => Packet::HostReplyV5(ReplyV5 { reply, ..r }),
    })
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

/// Both admission and pre-write substitution must include the JSON envelope
/// inside CustomMessage, even when the event itself uses a native layout.
pub enum AgentCompletion {
    Control,
    View,
}

impl AgentCompletion {
    pub fn failure(self, id: &str) -> Result<Event> {
        use serde_json::json;
        use yinz_types::agent::control::{AgentOutcome, AgentResponse};

        let message = "agent result exceeds Postcard limits";
        let (name, payload) = match self {
            Self::Control => {
                let response = AgentResponse {
                    message: Some(message.into()),
                    ..AgentResponse::new(AgentOutcome::Failed)
                };
                ("agent-response", json!({"id":id, "response":response}))
            },
            Self::View => (
                "agent-view-response",
                json!({"id":id, "reply":{"error":{"code":"failed", "message":message}}}),
            ),
        };
        // Bound expansion of an escaped ID before staging the outer event.
        let mut frame = CODEC
            .encode_json(&payload)
            .context("encode agent failure")?;
        frame.drain(..HEADER_LEN);
        Ok(Event::CustomMessage(
            name.into(),
            String::from_utf8(frame).context("agent failure UTF-8")?,
        ))
    }
}

// Reserve a full ordinary path even if every character needs JSON escaping.
// A finder can return a longer path or an arbitrary error. The host substitutes
// a correlated failure if that result cannot be staged.
const PICK_PATH_BYTES: usize = 4096;

impl ActionCompletion<'_> {
    // Avoid constructing sample events for small requests. Even six-byte JSON
    // escapes, the largest base64 chunk, fixed tags and actor fit in this bound.
    // Near either limit use the actual role's encoder, including aggregate items.
    fn needs_projection(&self, bytes: usize, items: usize) -> Result<bool> {
        let Codec::Postcard(n) = self.codec else {
            return Ok(false);
        };
        let typed = n.typed_events(self.worker);
        let limit = if typed { v::MAX_FRAME } else { MAX_JSON };
        ensure!(bytes <= limit && items <= MAX_ITEMS, "event too large");
        let chunk = MAX_WEB_STREAM_CHUNK_BYTES.max(COMMAND_OUTPUT_CHUNK_BYTES);
        let reserve = 256 + (2 * chunk).max(6 * PICK_PATH_BYTES);
        let expansion = if typed { 1 } else { 6 };
        // Two five-byte lengths per map entry also cover JSON delimiters.
        Ok(
            (!typed && items >= MAX_ITEMS / 2)
                || bytes + items * 10 > (limit - reserve) / expansion,
        )
    }

    fn check_service(&self, command: &PluginCommand) -> Result<()> {
        use PluginCommand::*;
        match command {
            SpawnAgent { context, .. } => {
                // Reserve the key even when the host will shorten an alias.
                // The host checks the resolved value before launch.
                let mut origin = context.clone();
                origin.insert(AGENT_PANE_CONTEXT.into(), String::new());
                self.check_agent_exit(&origin)?;
            },
            RestartAgentPane { context, .. } => self.check_agent_exit(context)?,
            RunCommand(_, _, _, context, ..) | WebRequest(_, _, _, _, context, ..) => {
                if self.needs_projection(context_bytes(context), context.len())? {
                    self.check_event(native_failure_event(
                        matches!(command, WebRequest(..)),
                        context.clone(),
                    ))?;
                    if matches!(command, RunCommand(.., Some(true))) {
                        self.check_event(Event::RunCommandOutput {
                            data: vec![255; COMMAND_OUTPUT_CHUNK_BYTES],
                            stderr: false,
                            context: context.clone(),
                        })?;
                    }
                }
                if let WebRequest(_, _, _, _, _, Some(id), _) = command
                    && self.needs_projection(id.len(), 0)?
                {
                    self.check_event(Event::WebRequestStreamChunk {
                        stream_id: id.clone(),
                        chunk: vec![255; MAX_WEB_STREAM_CHUNK_BYTES],
                        done: false,
                        error: None,
                    })?;
                }
            },
            Pick(PickCommand::Start { request_id, .. })
                if self.needs_projection(request_id.len(), 0)? =>
            {
                self.check_event(Event::PickResult(PickResult {
                    request_id: request_id.clone(),
                    result: Ok(Some(format!("/{}", "\u{1}".repeat(PICK_PATH_BYTES - 1)))),
                }))?;
            },
            AgentControl { id, .. } => self
                .check_event(AgentCompletion::Control.failure(id)?)
                .context("agent-response exceeds negotiated delivery limits")?,
            AgentView { id, .. } => self
                .check_event(AgentCompletion::View.failure(id)?)
                .context("agent-view-response exceeds negotiated delivery limits")?,
            _ => {},
        }
        Ok(())
    }

    pub fn check_agent_exit(&self, context: &BTreeMap<String, String>) -> Result<()> {
        if self.needs_projection(context_bytes(context), context.len())? {
            self.check_event(Event::CommandPaneExited(
                yinz_types::internal_ids::TerminalId::new(u32::MAX),
                Some(i32::MIN),
                context.clone(),
            ))
            .context("CommandPaneExited exceeds negotiated delivery limits")?;
        }
        Ok(())
    }
}

fn context_bytes(context: &BTreeMap<String, String>) -> usize {
    context.iter().map(|(k, v)| k.len() + v.len()).sum()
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

    pub(super) fn typed_call_supported(&self, kind: CommandType) -> bool {
        self.at_least(2, 4) && ServiceCommand::supports(kind)
            || self.at_least(2, 3) && ConfigCommand::supports(kind)
    }

    pub(super) fn typed_call(
        &self,
        exchange_id: u64,
        actor: Option<&Option<v::Actor>>,
        permission_id: Option<&str>,
        command: &PluginCommand,
    ) -> Result<Vec<u8>> {
        let actor = actor.map(|a| a.as_ref().map(lifecycle::actor));
        let packet = if let PluginCommand::RegisterAgentProvider(provider) = command
            && self.has(2, 5)
        {
            Packet::HostCallV5(CallV5 {
                exchange_id,
                actor,
                permission_id,
                command: RequestV5::RegisterAgentProvider(Box::new(AgentProviderV2::project(
                    provider,
                )?)),
            })
        } else if ServiceCommand::supports(command.into()) {
            self.service_call(CallV4 {
                exchange_id,
                actor,
                permission_id,
                command: RequestV4::Service(Box::new(ServiceCommand::project(command)?)),
            })
        } else {
            self.previous_call(CallV3 {
                exchange_id,
                actor,
                permission_id,
                command: RequestV3::Configuration(Box::new(ConfigCommand::project(command)?)),
            })
        };
        self.encode(RunnerToHost, &packet)
    }

    /// Whether this selection can carry a registration's environment templates.
    fn registers_environment(&self) -> bool {
        if self.individual() {
            self.has(messages::command_id(CommandType::RegisterAgentProvider), 2)
        } else {
            self.has(2, 5)
        }
    }

    fn service_call<'a>(&self, c: CallV4<'a>) -> Packet<'a> {
        if self.has(2, 5) {
            Packet::HostCallV5(CallV5 {
                exchange_id: c.exchange_id,
                actor: c.actor,
                permission_id: c.permission_id,
                command: RequestV5::Previous(c.command),
            })
        } else {
            Packet::HostCallV4(c)
        }
    }

    fn service_answer(
        &self,
        exchange_id: u64,
        next_id: u64,
        reply: AnswerV4<'_>,
    ) -> Result<Vec<u8>> {
        let packet = if self.has(3, 5) {
            Packet::HostReplyV5(ReplyV5 {
                exchange_id,
                next_id,
                reply: AnswerV5::Previous(reply),
            })
        } else {
            Packet::HostReplyV4(ReplyV4 {
                exchange_id,
                next_id,
                reply,
            })
        };
        self.encode(HostToRunner, &packet)
    }

    fn previous_call<'a>(&self, c: CallV3<'a>) -> Packet<'a> {
        if self.at_least(2, 4) {
            self.service_call(CallV4 {
                exchange_id: c.exchange_id,
                actor: c.actor,
                permission_id: c.permission_id,
                command: RequestV4::Previous(c.command),
            })
        } else {
            Packet::HostCallV3(c)
        }
    }

    fn previous_answer(
        &self,
        exchange_id: u64,
        next_id: u64,
        reply: AnswerV3<'_>,
    ) -> Result<Vec<u8>> {
        if self.at_least(3, 4) {
            return self.service_answer(exchange_id, next_id, AnswerV4::Previous(reply));
        }
        let packet = Packet::HostReplyV3(ReplyV3 {
            exchange_id,
            next_id,
            reply,
        });
        self.encode(HostToRunner, &packet)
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
        let packet = if self.at_least(2, 3) {
            self.previous_call(CallV3 {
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
            if self.at_least(3, 3) {
                return self.previous_answer(exchange_id, next_id, AnswerV3::Other(reply));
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
