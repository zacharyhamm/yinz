//! Map the negotiated records directly to the session's lifecycle types.
//! Preserve the original guest projections for JSON and older revisions.
use super::*;
use crate::v1 as v;
use anyhow::bail;
use messages::{event_id, Body as IndividualBody};
use serde::Deserialize;
use v::{HostMessage as Host, Operation as Op, RunnerMessage as Runner};
use yinz_types::data::{CommandType, Event, PaneId, PipeMessage, PipeSource, PluginCommand};
use yinz_types::internal_ids::PluginId;
use Direction::{HostToRunner, RunnerToHost};

/// Legacy opt-in for pre-rollout peers. Current hosts and SDKs ignore it.
pub const TEST_POSTCARD: &str = "YINZ_TEST_PLUGIN_POSTCARD";
pub const FORCE_JSON: &str = "YINZ_PLUGIN_FORCE_JSON";

/// One per process, chosen at grant 1. An absent selection keeps JSON.
#[derive(Debug, Default)]
pub enum Codec {
    #[default]
    Json,
    Postcard(Negotiated),
}

impl From<Option<Negotiated>> for Codec {
    fn from(choice: Option<Negotiated>) -> Self {
        choice.map_or(Self::Json, Self::Postcard)
    }
}

impl Codec {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Json => "json/1",
            Self::Postcard(_) => CAPABILITY,
        }
    }

    /// For a successful revision 2 or higher HostReply use [Self::encode_success]
    /// with the command that selected the reply model.
    pub fn encode_host(&self, message: &Host) -> Result<Vec<u8>> {
        match self {
            Self::Json => CODEC.encode_json(message).context("encode host JSON"),
            Self::Postcard(n) => n.host(message),
        }
    }

    pub fn decode_host(&self, payload: &[u8]) -> Result<Host> {
        match self {
            Self::Json => serde_json::from_slice(payload).context("decode host JSON"),
            Self::Postcard(n) => host_message(n.decode_payload(HostToRunner, payload)?),
        }
    }

    pub fn encode_runner(&self, message: &Runner, limit: usize) -> Result<Vec<u8>> {
        let codec = FrameCodec::new(limit);
        match self {
            Self::Json => {
                check_runner_target(message)?;
                codec.encode_json(message).context("encode runner JSON")
            },
            Self::Postcard(n) => {
                let frame = n.runner(message)?;
                codec
                    .checked_size(frame.len() - HEADER_LEN)
                    .context("runner frame limit")?;
                Ok(frame)
            },
        }
    }

    pub fn decode_runner(&self, payload: &[u8]) -> Result<Runner> {
        match self {
            Self::Json => {
                let message = serde_json::from_slice(payload).context("decode runner JSON")?;
                check_runner_target(&message)?;
                Ok(message)
            },
            Self::Postcard(n) => {
                let packet = n.decode_payload(RunnerToHost, payload)?;
                if let Packet::Individual(m) = packet {
                    return match m.body {
                        IndividualBody::Raw(h, text) => Ok(Runner::HostCall(v::HostCall {
                            exchange_id: h.exchange_id,
                            actor: h.actor.map(|a| a.map(owned)),
                            permission_id: h.permission_id.map(str::to_owned),
                            command: json(text)?,
                        })),
                        IndividualBody::Command(kind, h, body) => {
                            let command = body.command()?;
                            ensure!(kind == (&command).into(), "wrong command ID");
                            // Scripted readers have no session. The host additionally
                            // checks the initiating role in PendingCommand::decode.
                            ensure!(
                                [false, true].into_iter().any(|worker| n
                                    .completions(&command, worker)
                                    .is_ok_and(|paths| paths == h.completions)),
                                "wrong completion paths"
                            );
                            Ok(Runner::HostCall(v::HostCall {
                                exchange_id: h.exchange_id,
                                actor: h.actor.map(|a| a.map(owned)),
                                permission_id: h.permission_id.map(str::to_owned),
                                command: crate::encode_command(command)?,
                            }))
                        },
                        IndividualBody::Register(h, provider) => {
                            ensure!(h.completions.is_empty(), "wrong completion paths");
                            Ok(Runner::HostCall(v::HostCall {
                                exchange_id: h.exchange_id,
                                actor: h.actor.map(|a| a.map(owned)),
                                permission_id: h.permission_id.map(str::to_owned),
                                command: registration(provider)?,
                            }))
                        },
                        IndividualBody::Finished(f) => runner_message(Packet::FinishedV2(f)),
                        _ => bail!("expected runner packet"),
                    };
                }
                let typed = matches!(packet, Packet::ControlCall(_));
                let message = runner_message(packet)?;
                if let Runner::HostCall(c) = &message
                    && raw_kind(&c.command).is_some_and(Control::covers)
                {
                    ensure!(typed == n.controls()?, "wrong control request encoding");
                    if !typed {
                        check_runner_target(&message)?;
                    }
                }
                Ok(message)
            },
        }
    }

    /// Frame admission belongs to the selected decoder/encoder. Only JSON
    /// needs the extra canonical base64 selection check on named captures.
    pub fn finish(
        &self,
        session: &mut v::Session,
        f: &mut v::Finished,
        limits: v::PortLimits,
    ) -> Result<()> {
        session.finish_terminal(f, limits, matches!(self, Self::Json))
    }
}

fn check_runner_target(message: &Runner) -> Result<()> {
    if let Runner::HostCall(call) = message
        && let Some(kind) = raw_kind(&call.command)
    {
        raw_target(kind, &call.command)?;
    }
    Ok(())
}

fn registration(provider: Box<AgentProviderV2<'_>>) -> Result<v::Json> {
    crate::encode_command(PluginCommand::RegisterAgentProvider((*provider).guest()?))
}

pub(super) fn opaque(value: &impl serde::Serialize) -> Result<String> {
    let mut frame = FrameCodec::new(MAX_JSON)
        .encode_json(value)
        .context("stage opaque JSON")?;
    frame.drain(..HEADER_LEN);
    String::from_utf8(frame).context("opaque JSON UTF-8")
}

fn json(text: Json<'_>) -> Result<v::Json> {
    v::literal::parse(text.0).context("read guest JSON")
}

fn data(value: Data<'_>) -> Result<v::Json> {
    // Typed event and command byte positions need their own application
    // codecs. Never reinterpret arbitrary raw bytes as a JSON marker.
    let Data::Json(text) = value else {
        bail!("unsupported guest body encoding")
    };
    json(text)
}

pub(super) fn actor(a: &v::Actor) -> Actor<'_> {
    Actor {
        id: a.id,
        generation: a.generation.as_deref(),
    }
}
pub(super) fn owned(a: Actor<'_>) -> v::Actor {
    v::Actor {
        id: a.id,
        generation: a.generation.map(str::to_owned),
    }
}

fn pairs(config: &v::Json) -> Result<Vec<Pair<'_>>> {
    let map = config.as_object().context("expected configuration")?;
    ensure!(map.len() <= MAX_ITEMS, "configuration item limit");
    map.iter()
        .map(|(key, value)| {
            Ok(Pair {
                key,
                value: value.as_str().context("expected configuration string")?,
            })
        })
        .collect()
}
fn fields(map: &std::collections::BTreeMap<String, String>) -> Result<Vec<Pair<'_>>> {
    ensure!(map.len() <= MAX_ITEMS, "map item limit");
    Ok(map.iter().map(|(key, value)| Pair { key, value }).collect())
}
fn strings(entries: Vec<Pair<'_>>) -> Result<std::collections::BTreeMap<String, String>> {
    let mut values = std::collections::BTreeMap::new();
    for Pair { key, value } in entries {
        ensure!(
            values.insert(key.into(), value.into()).is_none(),
            "duplicate map key"
        );
    }
    Ok(values)
}

enum EventSource<'a> {
    Typed(&'a Event),
    Legacy(Json<'a>),
}

impl Negotiated {
    /// Update and Event independently negotiate whether the tag is outside
    /// the opaque JSON budget.
    pub fn separates_event_tag(&self, worker: bool) -> bool {
        self.has(if worker { 20 } else { 6 }, 2)
    }

    /// The role determines which independently selected revision to use.
    pub fn typed_events(&self, worker: bool) -> bool {
        let id = if worker { 20 } else { 6 };
        self.has(id, 3) || self.has(id, 4) || self.typed_actions(worker)
    }

    pub(super) fn typed_actions(&self, worker: bool) -> bool {
        let id = if worker { 20 } else { 6 };
        self.individual() || self.at_least(id, 5)
    }

    fn typed(&self, call: Call<'_>, worker: bool, event: EventSource<'_>) -> Result<Vec<u8>> {
        let view;
        let id = if worker { 20 } else { 6 };
        if self.individual() {
            let EventSource::Typed(event) = event else {
                bail!("expected typed event")
            };
            let id = event_id(event.into(), worker);
            let (_, revision) = self.selected(id)?;
            let body = if let Event::PaneUpdate(panes) = event
                && revision == 1
            {
                IndividualBody::Panes(worker, call, ManifestV1::project(panes)?)
            } else if let Event::AgentProvidersChanged(list) = event
                && revision == 2
            {
                IndividualBody::ProvidersChanged(worker, call, Vec::project(list)?)
            } else {
                view = event_view(event)?;
                IndividualBody::Event(
                    worker,
                    DeliveryV6 {
                        call,
                        event: EventV6::project(&view)?,
                    },
                )
            };
            return self.message(id, body);
        }
        let packet = if self.has(id, 7) {
            let EventSource::Typed(event) = event else {
                bail!("expected typed event")
            };
            view = event_view(event)?;
            let d = DeliveryV7 {
                call,
                event: EventV7::project(&view)?,
            };
            if worker {
                Packet::EventV7(d)
            } else {
                Packet::UpdateV7(d)
            }
        } else if self.has(id, 6) {
            let EventSource::Typed(event) = event else {
                bail!("expected typed event")
            };
            view = event_view(event)?;
            let d = DeliveryV6 {
                call,
                event: EventV6::project(&view)?,
            };
            if worker {
                Packet::EventV6(d)
            } else {
                Packet::UpdateV6(d)
            }
        } else if self.has(id, 5) {
            let event = match event {
                EventSource::Typed(e) => {
                    view = event_view(e)?;
                    EventV5::project(&view)?
                },
                EventSource::Legacy(json) => EventV5::PluginDataChanged(json),
            };
            let d = DeliveryV5 { call, event };
            if worker {
                Packet::EventV5(d)
            } else {
                Packet::UpdateV5(d)
            }
        } else if self.has(id, 3) {
            let event = match event {
                EventSource::Typed(e) => EventV3::project(e)?,
                EventSource::Legacy(json) => EventV3::Legacy(json),
            };
            let d = DeliveryV3 { call, event };
            if worker {
                Packet::EventV3(d)
            } else {
                Packet::UpdateV3(d)
            }
        } else {
            let event = match event {
                EventSource::Typed(e) => EventV4::project(e)?,
                EventSource::Legacy(json) => EventV4::Legacy(json),
            };
            let d = DeliveryV4 { call, event };
            if worker {
                Packet::EventV4(d)
            } else {
                Packet::UpdateV4(d)
            }
        };
        self.encode(HostToRunner, &packet)
    }

    fn json_event(&self, call: Call<'_>, worker: bool, value: &v::Json) -> Result<Vec<u8>> {
        if self.typed_events(worker) {
            if legacy_event(value)
                && !self.individual()
                && !self.at_least(if worker { 20 } else { 6 }, 6)
                && (!self.typed_actions(worker) || value.get("PluginDataChanged").is_some())
            {
                return self.typed(call, worker, EventSource::Legacy(Json(&opaque(value)?)));
            }
            let event = if legacy_event(value) {
                check_raw_depth(value)?;
                crate::decode_event_lenient(value.clone())?
            } else {
                crate::decode_event(value.clone())?
            };
            return self.typed(call, worker, EventSource::Typed(&event));
        }
        // These revisions carry the v1 value, and an older reader rejects unknown fields.
        let mut value = std::borrow::Cow::Borrowed(value);
        if value.get("AgentProvidersChanged").is_some() {
            crate::provider_environment::omit_from_json(value.to_mut());
        }
        let value = value.as_ref();
        let text;
        let packet = if self.separates_event_tag(worker) {
            let event = match value {
                v::Json::String(name) => EventBody::Unit(name),
                v::Json::Object(map) if map.len() == 1 => {
                    let (name, body) = map.iter().next().context("missing event tag")?;
                    text = opaque(body)?;
                    EventBody::Tagged(Tagged {
                        name,
                        body: Data::Json(Json(&text)),
                    })
                },
                other => {
                    text = opaque(other)?;
                    EventBody::Opaque(Json(&text))
                },
            };
            let packet = EventDelivery { call, event };
            if worker {
                Packet::EventV2(packet)
            } else {
                Packet::UpdateV2(packet)
            }
        } else {
            text = opaque(value)?;
            let packet = delivery(call, &text);
            if worker {
                Packet::Event(packet)
            } else {
                Packet::Update(packet)
            }
        };
        self.encode(HostToRunner, &packet)
    }

    fn host(&self, message: &Host) -> Result<Vec<u8>> {
        let send = |p| self.encode(HostToRunner, &p);
        match message {
            Host::Hello(_) => bail!("Hello must use JSON"),
            Host::Initialize(i) => send(Packet::Initialize(Initialize {
                exchange_id: i.exchange_id,
                plugin_id: i.plugin.id,
                location: Json(&opaque(&i.plugin.location)?),
                generation: i.plugin.generation,
                role: match &i.role {
                    v::Role::Parent => Role::Parent(()),
                    v::Role::Worker(w) => Role::Worker(&w.name),
                },
                entry: i
                    .entry
                    .as_ref()
                    .map(|p| p.to_str().context("non-UTF8 entry"))
                    .transpose()?,
                root: i.root.to_str().context("non-UTF8 root")?,
                binary: &i.server.binary,
                session: i.server.session.as_deref(),
                incarnation: i.server.incarnation.as_deref(),
                runner: Json(&opaque(&i.runner)?),
            })),
            Host::HostReply(r) if !self.has(3, 1) && r.reply.is_ok() => {
                bail!("revision 2 or higher HostReply success requires Codec::encode_success")
            },
            Host::HostReply(r) => self.answer(
                r.exchange_id,
                r.next_id,
                Model::Legacy(()),
                r.reply.as_ref().map_err(Clone::clone),
            ),
            Host::Call(c) => self.operation(c),
        }
    }

    fn operation(&self, c: &v::Call) -> Result<Vec<u8>> {
        let call = Call {
            exchange_id: c.exchange_id,
            generation: c.generation,
            actor: c.actor.as_ref().map(actor),
            restore: c.entry == v::Entry::Restore,
            continued: c.group == v::Group::Continue,
        };
        let text;
        let packet = match &c.operation {
            Op::ConfiguredLoad {
                configuration,
                initial_render,
            } if self.has(5, 2) => Packet::LoadV2(ConfiguredLoad {
                call,
                configuration: fields(configuration)?,
                initial_render: *initial_render,
            }),
            Op::ConfiguredLoad {
                configuration,
                initial_render,
            } => {
                text = opaque(configuration)?;
                Packet::Load(Load {
                    call,
                    configuration: Json(&text),
                    initial_render: *initial_render,
                })
            },
            Op::Load(l) if self.has(5, 2) => Packet::LoadV2(ConfiguredLoad {
                call,
                configuration: pairs(&l.configuration)?,
                initial_render: l.initial_render,
            }),
            Op::Load(l) => {
                text = opaque(&l.configuration)?;
                Packet::Load(Load {
                    call,
                    configuration: Json(&text),
                    initial_render: l.initial_render,
                })
            },
            Op::Tick => Packet::Tick(call),
            Op::RetireClient(r) => Packet::RetireClient(RetireClient {
                call,
                client: actor(&r.client),
            }),
            Op::PermissionResult(p) => Packet::PermissionResult(PermissionResult {
                call,
                id: &p.id,
                outcome: match &p.outcome {
                    Ok(v::PermissionStatus::Granted) => Permission::Granted(()),
                    Ok(v::PermissionStatus::Denied) => Permission::Denied(()),
                    Err(error) => Permission::Error(error),
                },
            }),
            Op::Unload => Packet::Unload(call),
            Op::UnloadStatus => Packet::UnloadStatus(call),
            Op::Cancel => Packet::Cancel(call),
            Op::Render(r) => Packet::Render(Render {
                call,
                rows: r.rows.try_into().context("render rows")?,
                columns: r.columns.try_into().context("render columns")?,
            }),
            Op::DescribeMap { configuration } if self.has(17, 2) => Packet::DescribeV2(Describe {
                call,
                configuration: fields(configuration)?,
            }),
            Op::DescribeMap { configuration } => {
                text = opaque(configuration)?;
                Packet::Describe(Delivery {
                    call,
                    payload: Data::Json(Json(&text)),
                })
            },
            Op::Describe(d) if self.has(17, 2) => Packet::DescribeV2(Describe {
                call,
                configuration: pairs(&d.configuration)?,
            }),
            Op::DescribeNames => Packet::DescribeNames(call),
            Op::Message(m) => Packet::Message(Message {
                call,
                name: &m.name,
                payload: &m.payload,
            }),
            Op::PipeMessage { message } if !self.has(14, 2) => {
                text = opaque(message)?;
                Packet::Pipe(Delivery {
                    call,
                    payload: Data::Json(Json(&text)),
                })
            },
            Op::PipeMessage { message } => pipe_packet(call, message)?,
            Op::Pipe(d) if self.has(14, 2) => {
                let pipe = PipeMessage::deserialize(&d.message).context("invalid pipe message")?;
                return self.encode(HostToRunner, &pipe_packet(call, &pipe)?);
            },
            Op::Palette(d) if self.has(15, 2) => {
                text = opaque(&d.message)?;
                Packet::PaletteV2(Palette {
                    call,
                    message: Json(&text),
                })
            },
            Op::Web(w) if self.has(16, 2) => {
                text = opaque(&w.request)?;
                Packet::WebV2(Web {
                    call,
                    request: Json(&text),
                })
            },
            Op::ParentUpdate { event } | Op::WorkerEvent { event } => {
                let worker = matches!(c.operation, Op::WorkerEvent { .. });
                if self.typed_events(worker)
                    && match event.as_ref() {
                        Event::PluginDataChanged { .. } => {
                            self.individual() || self.at_least(if worker { 20 } else { 6 }, 6)
                        },
                        Event::UserAction(..)
                        | Event::ActionComplete(..)
                        | Event::ModeUpdate(_)
                        | Event::InitialKeybinds(_) => self.typed_actions(worker),
                        _ => true,
                    }
                {
                    return self.typed(call, worker, EventSource::Typed(event));
                }
                let view = event_view(event)?;
                return self.json_event(call, worker, &crate::encode_event(&view)?);
            },
            Op::Update(e) | Op::Event(e) => {
                let worker = matches!(c.operation, Op::Event(_));
                return self.json_event(call, worker, &e.event);
            },
            Op::Describe(d) => {
                text = opaque(&d.configuration)?;
                Packet::Describe(delivery(call, &text))
            },
            Op::Pipe(d) => {
                text = opaque(&d.message)?;
                Packet::Pipe(delivery(call, &text))
            },
            Op::Palette(d) => {
                text = opaque(&d.message)?;
                Packet::Palette(delivery(call, &text))
            },
            Op::Web(w) => {
                text = opaque(&w.request)?;
                Packet::Web(delivery(call, &text))
            },
        };
        self.encode(HostToRunner, &packet)
    }
}

fn delivery<'a>(call: Call<'a>, text: &'a str) -> Delivery<'a> {
    Delivery {
        call,
        payload: Data::Json(Json(text)),
    }
}

fn pipe_packet<'a>(call: Call<'a>, pipe: &'a PipeMessage) -> Result<Packet<'a>> {
    Ok(Packet::PipeV2(Pipe {
        call,
        source: match &pipe.source {
            PipeSource::Cli(id) => Source::Cli(id),
            PipeSource::Plugin(id) => Source::Plugin(id.get()),
            PipeSource::Keybind => Source::Keybind(()),
        },
        name: &pipe.name,
        payload: pipe.payload.as_deref(),
        args: fields(&pipe.args)?,
        private: pipe.is_private,
        pane: pipe.pane_id.map(|p| match p {
            PaneId::Terminal(id) => Pane::Terminal(id.get()),
            PaneId::Plugin(id) => Pane::Plugin(id.get()),
        }),
        reply: pipe.call.as_deref(),
    }))
}

fn event(body: EventBody<'_>) -> Result<v::Event> {
    let event = match body {
        EventBody::Unit(name) => name.into(),
        EventBody::Tagged(t) => {
            v::Json::Object([(t.name.to_owned(), data(t.body)?)].into_iter().collect())
        },
        EventBody::Opaque(text) => json(text)?,
    };
    Ok(v::Event { event })
}

fn host_message(packet: Packet<'_>) -> Result<Host> {
    let (c, operation) = match packet {
        Packet::Individual(m) => match m.body {
            IndividualBody::Panes(worker, c, panes) => {
                (c, EventV3::PaneUpdate(panes).guest(worker)?)
            },
            IndividualBody::Event(worker, d) => (d.call, d.event.guest(worker)?),
            IndividualBody::ProvidersChanged(worker, c, list) => (c, provider_event(list, worker)?),
            IndividualBody::Providers(kind, h, list) => {
                return Ok(Host::HostReply(v::HostReply {
                    exchange_id: h.exchange_id,
                    next_id: h.next_id,
                    reply: Ok(crate::encode_host_reply(&kind, provider_success(list)?)?),
                }))
            },
            IndividualBody::RawSuccess(h, text) => {
                return Ok(Host::HostReply(v::HostReply {
                    exchange_id: h.exchange_id,
                    next_id: h.next_id,
                    reply: Ok(json(text)?),
                }))
            },
            IndividualBody::RawError(h, error) => {
                return Ok(Host::HostReply(v::HostReply {
                    exchange_id: h.exchange_id,
                    next_id: h.next_id,
                    reply: Err(error.into()),
                }))
            },
            IndividualBody::Success(kind, h, body) => {
                return Ok(Host::HostReply(v::HostReply {
                    exchange_id: h.exchange_id,
                    next_id: h.next_id,
                    reply: Ok(crate::encode_host_reply(&kind, body.reply(kind)?)?),
                }))
            },
            IndividualBody::Error(_, h, text) => {
                return Ok(Host::HostReply(v::HostReply {
                    exchange_id: h.exchange_id,
                    next_id: h.next_id,
                    reply: Err(text.into()),
                }))
            },
            _ => bail!("expected host packet"),
        },
        Packet::Initialize(i) => {
            return Ok(Host::Initialize(v::Initialize {
                exchange_id: i.exchange_id,
                plugin: v::Plugin {
                    id: i.plugin_id,
                    location: serde_json::from_str(i.location.0).context("plugin location")?,
                    generation: i.generation,
                },
                role: match i.role {
                    Role::Parent(()) => v::Role::Parent,
                    Role::Worker(name) => v::Role::Worker(v::Worker { name: name.into() }),
                },
                entry: i.entry.map(Into::into),
                root: i.root.into(),
                server: v::ServerMetadata {
                    binary: i.binary.into(),
                    session: i.session.map(str::to_owned),
                    incarnation: i.incarnation.map(str::to_owned),
                },
                runner: json(i.runner)?,
            }))
        },
        Packet::HostReplyV5(r) => {
            let (kind, list) = match r.reply.checked()? {
                AnswerV5::Previous(reply) => {
                    return host_message(Packet::HostReplyV4(ReplyV4 {
                        exchange_id: r.exchange_id,
                        next_id: r.next_id,
                        reply,
                    }))
                },
                AnswerV5::RegisterAgentProvider(list) => (CommandType::RegisterAgentProvider, list),
                AnswerV5::GetAgentProviders(list) => (CommandType::GetAgentProviders, list),
            };
            return Ok(Host::HostReply(v::HostReply {
                exchange_id: r.exchange_id,
                next_id: r.next_id,
                reply: Ok(crate::encode_host_reply(&kind, provider_success(list)?)?),
            }));
        },
        Packet::HostReplyV4(ReplyV4 {
            exchange_id,
            next_id,
            reply: AnswerV4::Service(s),
        }) => {
            return Ok(Host::HostReply(v::HostReply {
                exchange_id,
                next_id,
                reply: Ok(s.raw()?),
            }))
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
        }) => {
            return Ok(Host::HostReply(v::HostReply {
                exchange_id,
                next_id,
                reply: match reply {
                    AnswerV3::Other(Answer::Ok(s)) => Ok(json(s.value)?),
                    AnswerV3::Other(Answer::Err(e)) => Err(e.into()),
                    AnswerV3::Configuration(s) => Ok(s.raw()?),
                },
            }))
        },
        Packet::ControlSuccess(r) => {
            return Ok(Host::HostReply(v::HostReply {
                exchange_id: r.exchange_id,
                next_id: r.next_id,
                reply: Ok(control_json(&r.value.guest()?)?),
            }))
        },
        Packet::HostReplyV2(r) => {
            return Ok(Host::HostReply(v::HostReply {
                exchange_id: r.exchange_id,
                next_id: r.next_id,
                reply: match r.reply {
                    Answer::Ok(success) => Ok(json(success.value)?),
                    Answer::Err(s) => Err(s.into()),
                },
            }))
        },
        Packet::HostReply(r) => {
            return Ok(Host::HostReply(v::HostReply {
                exchange_id: r.exchange_id,
                next_id: r.next_id,
                reply: match r.reply {
                    Reply::Ok(value) => Ok(data(value)?),
                    Reply::Err(s) => Err(s.into()),
                },
            }))
        },
        Packet::Load(l) => (
            l.call,
            Op::Load(v::Load {
                configuration: json(l.configuration)?,
                initial_render: l.initial_render,
            }),
        ),
        Packet::LoadV2(l) => (
            l.call,
            Op::ConfiguredLoad {
                configuration: strings(l.configuration)?,
                initial_render: l.initial_render,
            },
        ),
        Packet::Tick(c) => (c, Op::Tick),
        Packet::RetireClient(r) => (
            r.call,
            Op::RetireClient(v::Retire {
                client: owned(r.client),
            }),
        ),
        Packet::PermissionResult(p) => (
            p.call,
            Op::PermissionResult(v::Permission {
                id: p.id.into(),
                outcome: match p.outcome {
                    Permission::Granted(()) => Ok(v::PermissionStatus::Granted),
                    Permission::Denied(()) => Ok(v::PermissionStatus::Denied),
                    Permission::Error(s) => Err(s.into()),
                },
            }),
        ),
        Packet::Unload(c) => (c, Op::Unload),
        Packet::UnloadStatus(c) => (c, Op::UnloadStatus),
        Packet::Cancel(c) => (c, Op::Cancel),
        Packet::Render(r) => (
            r.call,
            Op::Render(v::Render {
                rows: r.rows as usize,
                columns: r.columns as usize,
            }),
        ),
        Packet::DescribeNames(c) => (c, Op::DescribeNames),
        Packet::Message(m) => (
            m.call,
            Op::Message(v::Message {
                name: m.name.into(),
                payload: m.payload.into(),
            }),
        ),
        Packet::UpdateV3(d) => (d.call, d.event.guest(false)?),
        Packet::UpdateV4(d) => (d.call, d.event.guest(false)?),
        Packet::UpdateV5(d) => (d.call, d.event.guest(false)?),
        Packet::EventV3(d) => (d.call, d.event.guest(true)?),
        Packet::EventV4(d) => (d.call, d.event.guest(true)?),
        Packet::UpdateV6(d) => (d.call, d.event.guest(false)?),
        Packet::EventV6(d) => (d.call, d.event.guest(true)?),
        Packet::UpdateV7(d) => (d.call, d.event.guest(false)?),
        Packet::EventV7(d) => (d.call, d.event.guest(true)?),
        Packet::EventV5(d) => (d.call, d.event.guest(true)?),
        Packet::UpdateV2(d) => (d.call, Op::Update(event(d.event)?)),
        Packet::EventV2(d) => (d.call, Op::Event(event(d.event)?)),
        Packet::DescribeV2(d) => (
            d.call,
            Op::DescribeMap {
                configuration: strings(d.configuration)?,
            },
        ),
        Packet::PipeV2(p) => {
            let message = PipeMessage {
                source: match p.source {
                    Source::Cli(id) => PipeSource::Cli(id.into()),
                    Source::Plugin(id) => PipeSource::Plugin(PluginId::new(id)),
                    Source::Keybind(()) => PipeSource::Keybind,
                },
                name: p.name.into(),
                payload: p.payload.map(str::to_owned),
                args: strings(p.args)?,
                is_private: p.private,
                pane_id: p.pane.map(|pane| match pane {
                    Pane::Terminal(id) => PaneId::from_legacy(id, false),
                    Pane::Plugin(id) => PaneId::from_legacy(id, true),
                }),
                call: p.reply.map(str::to_owned),
            };
            (p.call, Op::PipeMessage { message })
        },
        Packet::PaletteV2(d) => (
            d.call,
            Op::Palette(v::Delivery {
                message: json(d.message)?,
            }),
        ),
        Packet::WebV2(d) => (
            d.call,
            Op::Web(v::Web {
                request: json(d.request)?,
            }),
        ),
        Packet::Update(d) => (
            d.call,
            Op::Update(v::Event {
                event: data(d.payload)?,
            }),
        ),
        Packet::Event(d) => (
            d.call,
            Op::Event(v::Event {
                event: data(d.payload)?,
            }),
        ),
        Packet::Describe(d) => (
            d.call,
            Op::Describe(v::Configuration {
                configuration: data(d.payload)?,
            }),
        ),
        Packet::Pipe(d) => (
            d.call,
            Op::Pipe(v::Delivery {
                message: data(d.payload)?,
            }),
        ),
        Packet::Palette(d) => (
            d.call,
            Op::Palette(v::Delivery {
                message: data(d.payload)?,
            }),
        ),
        Packet::Web(d) => (
            d.call,
            Op::Web(v::Web {
                request: data(d.payload)?,
            }),
        ),
        _ => bail!("expected host packet"),
    };
    Ok(Host::Call(v::Call {
        exchange_id: c.exchange_id,
        generation: c.generation,
        actor: c.actor.map(owned),
        entry: if c.restore {
            v::Entry::Restore
        } else {
            v::Entry::Enter
        },
        group: if c.continued {
            v::Group::Continue
        } else {
            v::Group::Start
        },
        operation,
    }))
}

impl Negotiated {
    fn runner(&self, message: &Runner) -> Result<Vec<u8>> {
        let f = match message {
            Runner::Ready(_) => bail!("Ready must use JSON"),
            Runner::HostCall(c) => {
                if self.individual() {
                    let command = match callback::individual_raw(c.command.clone())? {
                        Request::Raw(value) => {
                            return self.raw_request(
                                c.exchange_id,
                                c.actor.as_ref(),
                                c.permission_id.as_deref(),
                                &value,
                            )
                        },
                        Request::Typed(command) => command,
                    };
                    return self.request(
                        c.exchange_id,
                        c.actor.as_ref(),
                        c.permission_id.as_deref(),
                        &command,
                        false,
                    );
                }
                if raw_kind(&c.command).is_some_and(|kind| self.typed_call_supported(kind)) {
                    check_raw_command(&c.command)?;
                    return self.typed_call(
                        c.exchange_id,
                        c.actor.as_ref(),
                        c.permission_id.as_deref(),
                        &crate::decode_command(c.command.clone())?,
                    );
                }
                if let Some(kind) = raw_kind(&c.command).filter(|kind| Control::covers(*kind))
                    && self.controls()?
                {
                    return self.control(
                        c.exchange_id,
                        c.actor.as_ref(),
                        c.permission_id.as_deref(),
                        &raw_control(kind, c.command.clone())?,
                    );
                }
                check_runner_target(message)?;
                return self.callback(
                    c.exchange_id,
                    c.actor.as_ref(),
                    c.permission_id.as_deref(),
                    &Model::raw(&c.command)?,
                    &opaque(&c.command)?,
                );
            },
            Runner::Finished(f) => f,
        };
        let exchange_id = f.exchange_id;
        let render_requested = f.render_requested;
        let loaded = f.loaded;
        let output = f.output.text()?;
        let diagnostics = f.diagnostics.text()?;
        let busy = f.busy;
        let worker_init = f
            .worker_init
            .as_ref()
            .map(|w| -> Result<_> {
                Ok(WorkerInit {
                    bind: w.phase == v::Phase::Bind,
                    output: w.eval.output.text()?,
                    diagnostics: w.eval.diagnostics.text()?,
                })
            })
            .transpose()?;
        let error_detail = f.error_detail.as_ref().map(|d| match d {
            v::ErrorDetail::Entry => ErrorDetail::Entry(()),
            v::ErrorDetail::EvalLimit => ErrorDetail::EvalLimit(()),
            v::ErrorDetail::Setup(causes) => {
                ErrorDetail::Setup(causes.iter().map(String::as_str).collect())
            },
            v::ErrorDetail::InitErrorLimit(origin) => ErrorDetail::InitErrorLimit(match origin {
                v::Origin::Setup => Origin::Setup(()),
                v::Origin::Eval => Origin::Eval(()),
                v::Origin::Bind => Origin::Bind(()),
            }),
        });
        let edit = f.edit.as_ref().map(|e| Edit {
            written: e.written as u64,
            keep: e.keep as u64,
            replace: match &e.suffix {
                v::Suffix::Replace(s) => Some(s.as_str()),
                v::Suffix::Unchanged => None,
            },
        });
        let text;
        let packet = if self.individual() || self.has(4, 2) {
            let value = match &f.value {
                Ok(v::Value::Unit) => Outcome::Unit(()),
                Ok(v::Value::Frame(s)) => Outcome::Frame(s),
                Ok(v::Value::Unchanged) => Outcome::Unchanged(()),
                Ok(v::Value::Status(s)) => Outcome::Status(s.finished),
                Ok(v::Value::Pane(pane)) => {
                    Outcome::Pane(pane.as_bool().context("expected pane boolean")?)
                },
                Ok(v::Value::WorkerNames(names)) => {
                    Outcome::Names(names.iter().map(String::as_str).collect())
                },
                Ok(v::Value::Names(names)) => Outcome::Names(
                    names
                        .as_array()
                        .context("expected worker names")?
                        .iter()
                        .map(|n| n.as_str().context("expected worker name"))
                        .collect::<Result<_>>()?,
                ),
                Err(s) => Outcome::Error(s),
            };
            let terminal = Terminal {
                exchange_id,
                value,
                render_requested,
                loaded,
                output,
                diagnostics,
                busy,
                worker_init,
                error_detail,
                edit,
            };
            if self.individual() {
                let id = match terminal.value {
                    Outcome::Unit(_) => 30,
                    Outcome::Frame(_) => 31,
                    Outcome::Unchanged(_) => 32,
                    Outcome::Status(_) => 33,
                    Outcome::Pane(_) => 34,
                    Outcome::Names(_) => 35,
                    Outcome::Error(_) => 36,
                };
                return self.message(id, IndividualBody::Finished(terminal));
            }
            Packet::FinishedV2(terminal)
        } else {
            let value = match &f.value {
                Ok(v::Value::Unit) => Completion::Unit(()),
                Ok(v::Value::Frame(s)) => Completion::Frame(s),
                Ok(v::Value::Unchanged) => Completion::Unchanged(()),
                Ok(v::Value::Status(s)) => Completion::Status(s.finished),
                Ok(v::Value::Pane(pane)) => {
                    text = opaque(pane)?;
                    Completion::Pane(Json(&text))
                },
                Ok(v::Value::WorkerNames(names)) => {
                    text = opaque(names)?;
                    Completion::Names(Json(&text))
                },
                Ok(v::Value::Names(names)) => {
                    text = opaque(names)?;
                    Completion::Names(Json(&text))
                },
                Err(s) => Completion::Error(s),
            };
            Packet::Finished(Finished {
                exchange_id,
                value,
                render_requested,
                loaded,
                output,
                diagnostics,
                busy,
                worker_init,
                error_detail,
                edit,
            })
        };
        self.encode(RunnerToHost, &packet)
    }
}

fn previous_command(command: RequestV3<'_>, typed_services: bool) -> Result<v::Json> {
    match command {
        RequestV3::Configuration(command) => crate::encode_command(command.guest()?),
        RequestV3::Other(other) => {
            let command = json(other.command)?;
            ensure!(
                !raw_kind(&command).is_some_and(|k| ConfigCommand::supports(k)
                    || (typed_services && ServiceCommand::supports(k))),
                "expected typed command"
            );
            ensure!(
                Model::raw(&command)? == other.model,
                "mismatched reply model"
            );
            Ok(command)
        },
    }
}

pub(super) fn runner_message(packet: Packet<'_>) -> Result<Runner> {
    let (
        exchange_id,
        value,
        render_requested,
        loaded,
        output,
        diagnostics,
        busy,
        worker_init,
        error_detail,
        edit,
    ) = match packet {
        Packet::HostCallV5(c) => {
            let provider = match c.command.checked()? {
                RequestV5::Previous(command) => {
                    return runner_message(Packet::HostCallV4(CallV4 {
                        exchange_id: c.exchange_id,
                        actor: c.actor,
                        permission_id: c.permission_id,
                        command,
                    }))
                },
                RequestV5::RegisterAgentProvider(provider) => provider,
            };
            return Ok(Runner::HostCall(v::HostCall {
                exchange_id: c.exchange_id,
                actor: c.actor.map(|s| s.map(owned)),
                permission_id: c.permission_id.map(str::to_owned),
                command: registration(provider)?,
            }));
        },
        Packet::HostCallV4(c) => {
            let command = match c.command {
                RequestV4::Service(s) => crate::encode_command(s.guest()?)?,
                RequestV4::Previous(command) => previous_command(command, true)?,
            };
            return Ok(Runner::HostCall(v::HostCall {
                exchange_id: c.exchange_id,
                actor: c.actor.map(|s| s.map(owned)),
                permission_id: c.permission_id.map(str::to_owned),
                command,
            }));
        },
        Packet::ControlCall(c) => {
            return Ok(Runner::HostCall(v::HostCall {
                exchange_id: c.exchange_id,
                actor: c.actor.map(|s| s.map(owned)),
                permission_id: c.permission_id.map(str::to_owned),
                command: crate::encode_command(c.command.decode(c.model)?)?,
            }))
        },
        Packet::HostCallV3(c) => {
            let command = previous_command(c.command, false)?;
            return Ok(Runner::HostCall(v::HostCall {
                exchange_id: c.exchange_id,
                actor: c.actor.map(|s| s.map(owned)),
                permission_id: c.permission_id.map(str::to_owned),
                command,
            }));
        },
        Packet::HostCallV2(c) => {
            let command = json(c.command)?;
            ensure!(Model::raw(&command)? == c.model, "mismatched reply model");
            return Ok(Runner::HostCall(v::HostCall {
                exchange_id: c.exchange_id,
                actor: c.actor.map(|s| s.map(owned)),
                permission_id: c.permission_id.map(str::to_owned),
                command,
            }));
        },
        Packet::HostCall(c) => {
            return Ok(Runner::HostCall(v::HostCall {
                exchange_id: c.exchange_id,
                actor: c.actor.map(|s| s.map(owned)),
                permission_id: c.permission_id.map(str::to_owned),
                command: data(c.command)?,
            }))
        },
        Packet::FinishedV2(f) => {
            let value = match f.value {
                Outcome::Unit(()) => Ok(v::Value::Unit),
                Outcome::Frame(s) => Ok(v::Value::Frame(s.into())),
                Outcome::Unchanged(()) => Ok(v::Value::Unchanged),
                Outcome::Status(finished) => Ok(v::Value::Status(v::Status { finished })),
                Outcome::Pane(b) => Ok(v::Value::Pane(b.into())),
                Outcome::Names(names) => Ok(v::Value::WorkerNames(
                    names.into_iter().map(str::to_owned).collect(),
                )),
                Outcome::Error(s) => Err(s.to_owned()),
            };
            (
                f.exchange_id,
                value,
                f.render_requested,
                f.loaded,
                f.output,
                f.diagnostics,
                f.busy,
                f.worker_init,
                f.error_detail,
                f.edit,
            )
        },
        Packet::Finished(f) => {
            let value = match f.value {
                Completion::Unit(()) => Ok(v::Value::Unit),
                Completion::Frame(s) => Ok(v::Value::Frame(s.into())),
                Completion::Unchanged(()) => Ok(v::Value::Unchanged),
                Completion::Status(finished) => Ok(v::Value::Status(v::Status { finished })),
                Completion::Pane(b) => Ok(v::Value::Pane(json(b)?)),
                Completion::Names(names) => Ok(v::Value::Names(json(names)?)),
                Completion::Error(s) => Err(s.to_owned()),
            };
            (
                f.exchange_id,
                value,
                f.render_requested,
                f.loaded,
                f.output,
                f.diagnostics,
                f.busy,
                f.worker_init,
                f.error_detail,
                f.edit,
            )
        },
        _ => bail!("expected runner packet"),
    };
    Ok(Runner::Finished(v::Finished {
        exchange_id,
        value,
        render_requested,
        loaded,
        output: output.to_owned().into(),
        diagnostics: diagnostics.to_owned().into(),
        busy,
        worker_init: worker_init.map(|w| v::WorkerInit {
            phase: if w.bind {
                v::Phase::Bind
            } else {
                v::Phase::Eval
            },
            eval: v::Capture {
                output: w.output.to_owned().into(),
                diagnostics: w.diagnostics.to_owned().into(),
            },
        }),
        error_detail: error_detail.map(|d| match d {
            ErrorDetail::Entry(()) => v::ErrorDetail::Entry,
            ErrorDetail::EvalLimit(()) => v::ErrorDetail::EvalLimit,
            ErrorDetail::Setup(causes) => {
                v::ErrorDetail::Setup(causes.into_iter().map(str::to_owned).collect())
            },
            ErrorDetail::InitErrorLimit(origin) => v::ErrorDetail::InitErrorLimit(match origin {
                Origin::Setup(()) => v::Origin::Setup,
                Origin::Eval(()) => v::Origin::Eval,
                Origin::Bind(()) => v::Origin::Bind,
            }),
        }),
        edit: edit
            .map(|e| -> Result<_> {
                Ok(v::Edit {
                    written: e.written.try_into().context("log length")?,
                    keep: e.keep.try_into().context("log offset")?,
                    suffix: e
                        .replace
                        .map_or(v::Suffix::Unchanged, |s| v::Suffix::Replace(s.to_owned())),
                })
            })
            .transpose()?,
    }))
}
