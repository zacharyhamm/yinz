//! Command admission and the correlated reply on the already negotiated stream.
//! Keep the v1 application encoding, but read and write the selected native
//! model directly. Only raw callers and legacy projections need a JSON tree.
use super::*;
use crate::{reply_model, v1 as v, ReplyModel, TypedReply};
use anyhow::bail;
use serde::{de, Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use yinz_types::data::{CommandType, Event, PluginCommand};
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
                let reply = match Model::for_kind(kind)? {
                    $(Model::$name(()) => TypedReply::$name(
                        serde_json::from_str(&self.0).context("reading reply")?
                    ),)*
                    Model::Legacy(()) => return crate::decode_typed_reply(&kind, self.raw()?),
                };
                super::callback_shape::check(&reply, &self.0)?;
                crate::reply_validation::validate(&reply)?;
                Ok(reply)
            }
        }

        impl Granted {
            pub fn new(kind: CommandType, reply: TypedReply) -> Result<Self> {
                let model = Model::for_kind(kind)?;
                ensure!(reply_model(&kind) == reply.model(), "wrong reply model for {kind}");
                let payload = if model == Model::Legacy(()) {
                    Payload::Legacy(crate::encode_host_reply(&kind, reply)?)
                } else {
                    Payload::Native(Box::new(reply))
                };
                Ok(Self { model, payload })
            }

            #[cfg(feature = "test-support")]
            pub fn raw(&self) -> Result<v::Json> {
                match &self.payload {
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

impl Model {
    pub(super) fn raw(command: &v::Json) -> Result<Self> {
        let tag = command
            .as_str()
            .or_else(|| command.as_object()?.keys().next().map(String::as_str));
        match tag.and_then(|s| s.parse().ok()) {
            Some(kind) => Self::for_kind(kind),
            None => Ok(Self::Legacy(())),
        }
    }
}

pub struct CallbackSuccess(String);
impl CallbackSuccess {
    pub fn raw(self) -> Result<v::Json> {
        v::literal::parse(&self.0).context("read raw success")
    }
}

/// Borrow the application payload until the grant and actor have been checked.
pub struct CommandBody<'a> {
    text: &'a str,
    model: Option<Model>,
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
    fn decode(&self) -> Result<PluginCommand> {
        let kind = serde_json::Deserializer::from_str(self.text)
            .deserialize_any(CommandTag)
            .context("read command tag")?;
        let model = Model::for_kind(kind)?;
        ensure!(
            self.model.as_ref().is_none_or(|m| m == &model),
            "mismatched reply model for {kind}"
        );
        if direct(kind) {
            serde_json::from_str(self.text).context("decode plugin command")
        } else {
            crate::decode_command(v::literal::parse(self.text).context("read legacy command")?)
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

impl PendingCommand<'_> {
    pub fn decode(self) -> Result<PluginCommand> {
        let command = self.body.decode()?;
        self.codec.admit(self.session, &command)?;
        Ok(command)
    }

    #[cfg(feature = "test-support")]
    pub fn text(&self) -> &str {
        self.body.text
    }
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
                (n.has(2, 1) && n.has(3, 1)) || (n.has(2, 2) && n.has(3, 2)),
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
        if matches!(command, Subscribe(_) | Unsubscribe(_)) {
            ensure!(!worker, "workers cannot Subscribe or Unsubscribe");
        }
        if let Self::Postcard(n) = self {
            // Typed completions carry the admitted command's context as string
            // pairs. The failure adds no pairs and uses native bytes for its text.
            let typed = n.typed_events(worker);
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
    ) -> Result<(v::HostCall<Model>, Vec<u8>)> {
        let model = match call.command {
            Request::Typed(command) => {
                self.admit(session, &command)?;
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
                self.check_pair()?;
                Model::raw(command)?
            },
        };
        let codec = FrameCodec::new(limit);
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
                command: model,
            },
            frame,
        ))
    }

    pub fn decode_response<'a>(&self, payload: &'a [u8]) -> Result<Response<'a>> {
        let (exchange_id, actor, permission_id, text, model) = match self {
            Self::Json => match serde_json::from_slice(payload).context("decode runner JSON")? {
                Incoming::HostCall(c) => (
                    c.exchange_id,
                    c.actor,
                    c.permission_id,
                    c.command.get(),
                    None,
                ),
                Incoming::Finished(f) => return Ok(Response::Finished(f)),
            },
            Self::Postcard(n) => match n.decode_payload(RunnerToHost, payload)? {
                Packet::HostCallV2(c) => (
                    c.exchange_id,
                    c.actor.map(|a| a.map(lifecycle::owned)),
                    c.permission_id.map(str::to_owned),
                    c.command.0,
                    Some(c.model),
                ),
                Packet::HostCall(c) => {
                    let Data::Json(text) = c.command else {
                        bail!("unsupported command encoding")
                    };
                    (
                        c.exchange_id,
                        c.actor.map(|a| a.map(lifecycle::owned)),
                        c.permission_id.map(str::to_owned),
                        text.0,
                        None,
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
            command: CommandBody {
                text: text.trim(),
                model,
            },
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
        expected: &Model,
    ) -> Result<v::HostReply<CallbackSuccess>> {
        let (exchange_id, next_id, reply) = match self {
            Self::Json => {
                let Return::HostReply(r) =
                    serde_json::from_slice(payload).context("expected HostReply")?;
                (r.exchange_id, r.next_id, r.reply.map(RawValue::get))
            },
            Self::Postcard(n) => match n.decode_payload(HostToRunner, payload)? {
                Packet::HostReply(r) => (
                    r.exchange_id,
                    r.next_id,
                    match r.reply {
                        Reply::Ok(Data::Json(text)) => Ok(text.0),
                        Reply::Ok(_) => bail!("unsupported success encoding"),
                        Reply::Err(e) => Err(e.into()),
                    },
                ),
                Packet::HostReplyV2(r) => (
                    r.exchange_id,
                    r.next_id,
                    match r.reply {
                        Answer::Ok(success) => {
                            ensure!(&success.model == expected, "mismatched HostReply model");
                            Ok(success.value.0)
                        },
                        Answer::Err(e) => Err(e.into()),
                    },
                ),
                _ => bail!("expected HostReply"),
            },
        };
        Ok(v::HostReply {
            exchange_id,
            next_id,
            reply: reply.map(|s| CallbackSuccess(s.to_owned())),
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
    pub(super) fn callback(
        &self,
        exchange_id: u64,
        actor: Option<&Option<v::Actor>>,
        permission_id: Option<&str>,
        model: &Model,
        text: &str,
    ) -> Result<Vec<u8>> {
        let actor = actor.map(|a| a.as_ref().map(lifecycle::actor));
        let packet = if self.has(2, 2) {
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
        let packet = if self.has(3, 2) {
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
            Packet::HostReplyV2(BoundReply {
                exchange_id,
                next_id,
                reply,
            })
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
