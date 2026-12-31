//! Newer provider fields reach only peers that can read them.
use super::*;
use crate::{decode_command, prepare_provider_event, PROVIDER_FIELDS};
use v1::{HostMessage, Operation};
use yinz_types::{
    agent::provider::{AgentProvider, MidTurnInput},
    data::{CommandType, Event, PluginCommand},
};

/// The provider in the frozen frames. Changing it changes their bytes.
pub(super) fn frozen_provider() -> AgentProvider {
    serde_json::from_value(v1::json!({
        "kind": "env-agent",
        "executable": "env-agent",
        "launch": {
            "efforts": {"high": ["--high"]},
            "model_env": {"AGENT_MODEL": "{value}"},
            "effort_env": {"high": {"AGENT_EFFORT": "h"}, "low": {"AGENT_EFFORT": "l"}},
            "permission_env": {"skip": {"AGENT_ASK": "0"}},
            "permission_descriptions": {}
        },
        "input": {
            "slash_commands": true, "reset_command": "/new",
            "mid_turn": "queued", "clear_key_mid_turn": true
        }
    }))
    .unwrap()
}

/// Describes a mode that arguments declare and one that only the environment declares.
fn provider() -> AgentProvider {
    let mut provider = frozen_provider();
    let launch = &mut provider.launch;
    launch
        .permissions
        .insert("ask".into(), vec!["--ask".into()]);
    launch.permission_descriptions = [("ask", "Asks first"), ("skip", "Never asks")]
        .map(|(mode, text)| (mode.into(), text.into()))
        .into();
    provider.validate().unwrap();
    provider
}

fn plain() -> AgentProvider {
    let mut provider = provider();
    provider.clear_negotiated_fields();
    provider.validate().unwrap();
    let descriptions = &provider.launch.permission_descriptions;
    assert_eq!(descriptions.keys().collect::<Vec<_>>(), ["ask"]);
    provider
}

fn original(keep: impl Fn(u64, u64) -> bool) -> Result<Codec> {
    let host = handshake();
    let mut offer: v1::Json = CODEC.read_json(&mut host.offer()?.as_slice())?;
    offer["PostcardOffer"]["revisions"]
        .as_array_mut()
        .unwrap()
        .retain(|r| keep(r["id"].as_u64().unwrap(), r["revision"].as_u64().unwrap()));
    let (_, runner) = host.respond(&CODEC.encode_json(&offer)?)?;
    Ok(Codec::Postcard(runner.unwrap()))
}

fn session() -> v1::Session {
    let mut session = v1::Session::negotiate(&v1::Hello::default(), v1::Ready::fixture()).unwrap();
    let hosts: Vec<HostMessage> = serde_json::from_str(include_str!("../v1/host.json")).unwrap();
    let HostMessage::Initialize(init) = &hosts[1] else {
        panic!()
    };
    session.initialize(init).unwrap();
    session
}

/// The host sends a typed event or its v1 JSON, depending on the selected codec.
fn event(worker: bool, json: bool, list: Vec<AgentProvider>) -> HostMessage {
    let event = Box::new(Event::AgentProvidersChanged(list));
    let delivery = v1::Event {
        event: crate::encode_event(&event).unwrap(),
    };
    HostMessage::Call(v1::Call {
        exchange_id: 3,
        generation: 7,
        actor: None,
        entry: v1::Entry::Enter,
        group: v1::Group::Start,
        operation: match (worker, json) {
            (true, true) => Operation::Event(delivery),
            (false, true) => Operation::Update(delivery),
            (true, false) => Operation::WorkerEvent { event },
            (false, false) => Operation::ParentUpdate { event },
        },
    })
}

fn delivered(codec: &Codec, message: &HostMessage) -> Result<Event> {
    let HostMessage::Call(call) = codec.decode_host(&codec.encode_host(message)?[4..])? else {
        panic!()
    };
    Ok(match call.operation {
        Operation::ParentUpdate { event } | Operation::WorkerEvent { event } => *event,
        Operation::Update(e) | Operation::Event(e) => crate::decode_event(e.event)?,
        _ => panic!("expected an event"),
    })
}

/// Each codec and whether it carries the templates in calls, replies and events.
fn codecs() -> Result<Vec<(Codec, bool)>> {
    let mut codecs = vec![
        (messages(|_, _| true)?, true),
        (messages(|_, revision| revision == 1)?, false),
        (original(|_, _| true)?, true),
    ];
    for last in 1..=6 {
        let calls = last.min(4);
        codecs.push((
            original(move |id, revision| {
                revision <= if matches!(id, 2 | 3) { calls } else { last }
            })?,
            false,
        ));
    }
    Ok(codecs)
}

#[test]
fn provider_environment_survives_only_revisions_that_declare_it() -> Result<()> {
    let session = session();
    let command = PluginCommand::RegisterAgentProvider(provider());
    let older = PluginCommand::RegisterAgentProvider(plain());
    for (index, (codec, carries)) in codecs()?.into_iter().enumerate() {
        let expected = if carries { provider() } else { plain() };
        for (worker, json) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(
                delivered(&codec, &event(worker, json, vec![provider(), plain()]))?,
                Event::AgentProvidersChanged(vec![expected.clone(), plain()]),
                "codec {index}, worker {worker}, JSON {json}"
            );
        }
        for raw in [false, true] {
            let call = |command: &PluginCommand| {
                Ok::<_, anyhow::Error>(v1::HostCall {
                    exchange_id: 3,
                    actor: Some(None),
                    permission_id: None,
                    command: if raw {
                        Request::Raw(crate::encode_command(command.clone())?)
                    } else {
                        command.clone().into()
                    },
                })
            };
            let sent = codec.prepare_callback(&session, call(&command)?, v1::MAX_FRAME);
            let (pending, frame) = if carries {
                sent?
            } else {
                let error = format!("{:#}", sent.err().context("lost the templates")?);
                assert!(error.contains("model_env"), "codec {index}: {error}");
                codec.prepare_callback(&session, call(&older)?, v1::MAX_FRAME)?
            };
            let Response::HostCall(received) = codec.decode_response(&frame[4..])? else {
                panic!()
            };
            let decoded = codec.pending(&session, received.command).decode()?;
            assert_eq!(
                decoded,
                if carries {
                    command.clone()
                } else {
                    older.clone()
                }
            );
            // The list reaches either peer after a successful registration.
            let kind = CommandType::RegisterAgentProvider;
            let reply = crate::TypedReply::AgentProviders(vec![provider()]);
            let frame = codec.encode_success(3, 4, Granted::new(kind, reply)?)?;
            let answer = codec
                .decode_answer(&frame[4..], &pending.command)?
                .reply
                .unwrap();
            assert_eq!(
                answer.typed(kind)?,
                crate::TypedReply::AgentProviders(vec![expected.clone()]),
                "codec {index}"
            );
        }
    }
    Ok(())
}

/// Either kind of field alone is negotiated, and one that is lost refuses the registration.
#[test]
fn provider_mid_turn_input_alone_is_negotiated() -> Result<()> {
    let session = session();
    let mut joins = plain();
    joins.input.as_mut().unwrap().mid_turn = Some(MidTurnInput::Joins);
    for (index, (codec, carries)) in codecs()?.into_iter().enumerate() {
        let list = event(false, false, vec![joins.clone()]);
        assert_eq!(
            delivered(&codec, &list)?,
            Event::AgentProvidersChanged(vec![if carries { joins.clone() } else { plain() }]),
            "codec {index}"
        );
        let call = v1::HostCall {
            exchange_id: 3,
            actor: Some(None),
            permission_id: None,
            command: PluginCommand::RegisterAgentProvider(joins.clone()).into(),
        };
        match codec.prepare_callback(&session, call, v1::MAX_FRAME) {
            Ok((_, frame)) => {
                assert!(carries, "codec {index}");
                let Response::HostCall(received) = codec.decode_response(&frame[4..])? else {
                    panic!()
                };
                assert_eq!(
                    codec.pending(&session, received.command).decode()?,
                    PluginCommand::RegisterAgentProvider(joins.clone())
                );
            },
            Err(error) => {
                assert!(!carries, "codec {index}: {error:#}");
                assert!(format!("{error:#}").contains("mid_turn"), "{error:#}");
            },
        }
    }
    Ok(())
}

#[test]
fn a_registration_that_would_lose_one_new_field_is_refused() -> Result<()> {
    let session = session();
    for input in [
        v1::json!({"slash_commands": true}),
        v1::json!({"reset_command": "/new"}),
    ] {
        let mut provider = plain();
        provider.input = serde_json::from_value(input)?;
        for (codec, carries) in codecs()? {
            let call = v1::HostCall {
                exchange_id: 3,
                actor: Some(None),
                permission_id: None,
                command: PluginCommand::RegisterAgentProvider(provider.clone()).into(),
            };
            let sent = codec.prepare_callback(&session, call, v1::MAX_FRAME);
            assert_eq!(sent.is_ok(), carries);
            if let Err(error) = sent {
                assert!(format!("{error:#}").contains("reset_command"));
            }
        }
    }
    Ok(())
}

#[test]
fn provider_environment_uses_one_encoding_per_revision() -> Result<()> {
    // A provider without templates is not an excuse to use the previous tag.
    let n = negotiate_revision(2, 5);
    let command = PluginCommand::RegisterAgentProvider(plain());
    let packet = Packet::HostCallV5(CallV5 {
        exchange_id: 3,
        actor: Some(None),
        permission_id: None,
        command: RequestV5::Previous(RequestV4::Service(Box::new(ServiceCommand::project(
            &command,
        )?))),
    });
    let frame = n.encode(RunnerToHost, &packet)?;
    assert!(Codec::Postcard(n).decode_response(&frame[4..]).is_err());

    let list = Event::AgentProvidersChanged(vec![plain()]);
    let n = negotiate_revision(6, 7);
    let packet = Packet::UpdateV7(DeliveryV7 {
        call: call(),
        event: EventV7::Previous(EventV6::project(&list)?),
    });
    let frame = n.encode(HostToRunner, &packet)?;
    assert!(Codec::Postcard(n).decode_host(&frame[4..]).is_err());
    Ok(())
}

#[test]
fn provider_environment_reaches_json_runners_that_announce_it() -> Result<()> {
    let mut ready = v1::Ready::fixture();
    for announced in [false, true] {
        if announced {
            ready.capabilities.push(PROVIDER_FIELDS.into());
        }
        let expected = if announced { provider() } else { plain() };
        for (worker, json) in [(false, false), (true, false), (false, true), (true, true)] {
            let HostMessage::Call(mut call) = event(worker, json, vec![provider()]) else {
                panic!()
            };
            prepare_provider_event(&Codec::Json, &ready, &mut call.operation);
            assert_eq!(
                delivered(&Codec::Json, &HostMessage::Call(call))?,
                Event::AgentProvidersChanged(vec![expected.clone()])
            );
        }
        for kind in [
            CommandType::RegisterAgentProvider,
            CommandType::GetAgentProviders,
        ] {
            let reply = crate::TypedReply::AgentProviders(vec![provider()]);
            let value = Granted::new(kind, reply)?.for_runner(&Codec::Json, &ready);
            let frame = Codec::Json.encode_success(3, 4, value)?;
            let HostMessage::HostReply(reply) = CODEC.read_json(&mut frame.as_slice())? else {
                panic!()
            };
            let list = reply.reply.unwrap();
            assert_eq!(list, v1::json!([expected]));
            assert_eq!(list[0]["launch"].get("model_env").is_some(), announced);
            for field in [
                "slash_commands",
                "reset_command",
                "mid_turn",
                "clear_key_mid_turn",
            ] {
                assert_eq!(list[0]["input"].get(field).is_some(), announced, "{field}");
            }
        }
    }
    // Existing definitions and announcements stay valid in both directions.
    let command = v1::json!({"RegisterAgentProvider": provider()});
    assert_eq!(
        decode_command(command)?,
        PluginCommand::RegisterAgentProvider(provider())
    );
    Ok(())
}
