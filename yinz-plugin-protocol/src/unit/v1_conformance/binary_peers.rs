//! A positional writer/reader independent of Rust's wire types and registry.
use super::*;
use yinz_plugin_protocol::postcard::{
    Codec, Granted, Handshake, Startup, CAPABILITY, MESSAGE_CAPABILITY,
};
use yinz_types::{
    data::{Event as GuestEvent, PaneId, PaneInfo, PaneManifest},
    internal_ids::{TabPosition, TerminalId},
};

fn panes(new: bool) -> Operation {
    let pane = |id, title: &str, display: Option<&str>| PaneInfo {
        id,
        title: title.into(),
        display_title: display.filter(|_| new).map(str::to_owned),
        ..Default::default()
    };
    let manifest = PaneManifest {
        panes: [(
            TabPosition::new(5),
            vec![
                pane(PaneId::Terminal(TerminalId::new(4)), "alpha", Some("A")),
                pane(PaneId::Plugin(PluginId::new(4)), "beta", None),
                pane(PaneId::Terminal(TerminalId::new(9)), "gamma", Some("Last")),
            ],
        )]
        .into(),
    };
    Operation::ParentUpdate {
        event: Box::new(GuestEvent::PaneUpdate(manifest)),
    }
}

#[test]
fn postcard_binary_peers() -> Result<()> {
    for version in [1, 2, 3, 4] {
        for host in [true, false] {
            let role = if host { "runner" } else { "host" };
            let mut cmd = Command::new("python3");
            cmd.args([
                "-I",
                "-c",
                include_str!("pane_peer.py"),
                role,
                &version.to_string(),
            ]);
            let child = ProcessSupervisor::spawn(cmd)?;
            let end = Instant::now() + Duration::from_secs(20);
            let mut input = Timed(child.pipes.stdout, end);
            let mut output = Timed(child.pipes.stdin, end);
            let result = exchange(host, version, &mut input, &mut output);
            drop(output);
            let mut log = String::new();
            Timed(child.pipes.stderr, end)
                .take(4096)
                .read_to_string(&mut log)?;
            result.with_context(|| format!("pane peer v{version} {role}: {log}"))?;
            assert!(log.is_empty(), "{log}");
            exited(child.supervisor, end, true)?;
            if version <= 2 {
                println!("Rust ↔ Python {role} yinz-postcard-messages/1 Update.PaneUpdate={version} panes=3 Update.Timer=1 GetYinzVersion=1 Success.GetYinzVersion=1 grant=6");
            } else {
                println!("Rust ↔ Python {role} yinz-postcard/1 Update={version} Load=2 Finished=2 HostCall=HostReply=4 panes=3 callback=1.0 Tick=1 grant=6");
            }
        }
    }
    Ok(())
}

fn exchange(
    host: bool,
    version: u16,
    input: &mut impl Read,
    output: &mut impl Write,
) -> Result<()> {
    let individual = version <= 2;
    let (mut session, selected) = if host {
        let hello = Hello::default();
        CODEC.write_json(output, &HostMessage::Hello(hello.clone()))?;
        let RunnerMessage::Ready(ready) = CODEC.read_json(input)? else {
            bail!("expected Ready")
        };
        let session = Session::negotiate(&hello, ready)?;
        let handshake = Handshake::after_ready(session.ready()).context("missing upgrade")?;
        output.write_all(&handshake.offer()?)?;
        let selected = handshake.accept_payload(&CODEC.read_payload(input)?)?;
        (session, selected)
    } else {
        let HostMessage::Hello(hello) = CODEC.read_json(input)? else {
            bail!("expected Hello")
        };
        let mut ready = Ready::fixture();
        ready.capabilities = vec![CAPABILITY.into()];
        if individual {
            ready.capabilities.push(MESSAGE_CAPABILITY.into());
        }
        let session = Session::negotiate(&hello, ready.clone())?;
        CODEC.write_json(output, &RunnerMessage::Ready(ready))?;
        let Startup::Response(response, selected) =
            Startup::read(input, Handshake::after_ready(session.ready()))?
        else {
            bail!("unexpected JSON Initialize")
        };
        output.write_all(&response)?;
        (session, selected)
    };
    let selected = selected.context("binary exchange declined")?;
    assert_eq!(
        selected
            .entries()
            .map(|e| (e.id, e.revision))
            .collect::<Vec<_>>(),
        if individual {
            vec![
                (1, 1),
                (5, 2),
                (7, 1),
                (8, 1),
                (9, 1),
                (10, 1),
                (11, 1),
                (12, 1),
                (30, 1),
                (33, 1),
                (36, 1),
                (105, version),
                (109, 1),
                (1014, 1),
                (2014, 1),
                (3014, 1),
            ]
        } else {
            vec![
                (1, 1),
                (2, 4),
                (3, 4),
                (4, 2),
                (5, 2),
                (6, version),
                (7, 1),
                (8, 1),
                (9, 1),
                (10, 1),
                (11, 1),
                (12, 1),
            ]
        }
    );
    selected.restrict_capabilities(&mut session);
    let codec = Codec::Postcard(selected);
    let actor = Actor {
        id: 2,
        generation: None,
    };
    let call = |exchange_id, operation| {
        HostMessage::Call(Call {
            exchange_id,
            generation: 7,
            actor: Some(actor.clone()),
            entry: Entry::Enter,
            group: Group::Start,
            operation,
        })
    };
    if version % 2 == 1 {
        let err = codec.encode_host(&call(4, panes(true))).unwrap_err();
        assert!(format!("{err:#}").contains("display_title"));
    }
    let mut init = initialize(false);
    init.plugin.location = RunPluginLocation::File("/a".into());
    init.entry = Some("/a".into());
    for message in [
        HostMessage::Initialize(init),
        call(
            3,
            Operation::ConfiguredLoad {
                configuration: Default::default(),
                initial_render: true,
            },
        ),
        call(4, panes(version.is_multiple_of(2))),
        call(
            6,
            if individual {
                Operation::ParentUpdate {
                    event: Box::new(GuestEvent::Timer(
                        yinz_types::units::FractionalSeconds::new(0.25),
                    )),
                }
            } else {
                Operation::Tick
            },
        ),
    ] {
        let id = match &message {
            HostMessage::Initialize(i) => {
                session.initialize(i)?;
                i.exchange_id
            },
            HostMessage::Call(c) => {
                session.call(c)?;
                c.exchange_id
            },
            _ => unreachable!(),
        };
        if host {
            output.write_all(&codec.encode_host(&message)?)?;
        } else {
            assert_eq!(codec.decode_host(&CODEC.read_payload(input)?)?, message);
        }
        let mut grant = id;
        if id == 4 {
            let callback = HostCall {
                exchange_id: id,
                actor: Some(Some(actor.clone())),
                permission_id: None,
                command: json!("GetYinzVersion"),
            };
            assert!(session.host_call(&callback)?);
            let request = RunnerMessage::HostCall(callback);
            grant = session.next_id()?;
            let reply = HostReply {
                exchange_id: id,
                next_id: grant,
                reply: Ok(json!("1.0")),
            };
            if host {
                assert_eq!(codec.decode_runner(&CODEC.read_payload(input)?)?, request);
                let success = Granted::new(
                    CommandType::GetYinzVersion,
                    TypedReply::String("1.0".into()),
                )?;
                output.write_all(&codec.encode_success(id, grant, success)?)?;
            } else {
                output.write_all(&codec.encode_runner(&request, MAX_FRAME)?)?;
                assert_eq!(
                    codec.decode_host(&CODEC.read_payload(input)?)?,
                    HostMessage::HostReply(reply.clone())
                );
            }
            session.reply(&reply)?;
        }
        let mut finished = Finished::success(grant, Value::Unit);
        finished.loaded = id != 2;
        let terminal = RunnerMessage::Finished(finished.clone());
        if host {
            assert_eq!(codec.decode_runner(&CODEC.read_payload(input)?)?, terminal);
        } else {
            output.write_all(&codec.encode_runner(&terminal, MAX_FRAME)?)?;
        }
        session.finish(&mut finished)?;
    }
    Ok(())
}
