//! The retained SDK executable has no protocol implementation of its own.
use super::*;
use std::{
    io::{self, Write},
    os::{
        fd::{AsRawFd, RawFd},
        unix::{
            net::UnixListener,
            process::{CommandExt, ExitStatusExt},
        },
    },
};
use yinz_plugin_protocol::{
    exchange::AttachedError,
    postcard::{CAPABILITY, MESSAGE_CAPABILITY},
    supervisor::{ProcessStatus, ProcessSupervisor, Retirement, RetirementOutcome, SignalOutcome},
};

fn command(mode: &str) -> Command {
    let mut cmd =
        Command::new(std::env::var_os("YINZ_TEST_SDK_RUNNER").expect(
            "run `cargo x test -p yinz-plugin-protocol` to build and retain the SDK runner",
        ));
    cmd.arg(mode)
        .env_remove(yinz_plugin_protocol::postcard::FORCE_JSON);
    cmd
}
fn ready(s: &Session) {
    assert_eq!(s.ready().runner.name, "yinz-plugin-sdk");
    assert_eq!(
        s.ready().capabilities,
        [
            "render",
            yinz_plugin_protocol::PROVIDER_ENVIRONMENT,
            CAPABILITY,
            MESSAGE_CAPABILITY
        ]
    );
    assert_eq!(s.ready().version, 1);
}
fn start(mode: &str) -> Result<Peer> {
    let mut p = Peer::spawn(command(mode));
    assert_eq!(p.start(false)?, Finished::success(2, Value::Unit));
    ready(p.state.as_ref().unwrap());
    Ok(p)
}
fn load() -> Operation {
    Operation::Load(Load {
        configuration: json!({}),
        initial_render: true,
    })
}
fn update() -> Operation {
    Operation::Update(Event {
        event: json!("InputReceived"),
    })
}
fn actor(n: u8) -> Actor {
    Actor {
        id: 1,
        generation: Some(format!("00000000-0000-0000-0000-{n:012x}")),
    }
}
fn success(id: u64, value: Value, dirty: bool) -> Finished {
    Finished {
        loaded: true,
        render_requested: dirty,
        ..Finished::success(id, value)
    }
}
fn settled() -> Value {
    Value::Frame("settled".into())
}
fn status() -> Value {
    Value::Status(Status { finished: true })
}

#[test]
fn postcard_sdk_rejects_padded_control_and_worker_without_event() -> Result<()> {
    use yinz_plugin_protocol::postcard::{Codec, Handshake, MAX_CONTROL};
    for missing_event in [false, true] {
        let child = ProcessSupervisor::spawn(command("manifest-sdk"))?;
        let end = Instant::now() + Duration::from_secs(20);
        let mut writer = Timed(child.pipes.stdin, end);
        let mut reader = Timed(child.pipes.stdout, end);
        CODEC.write_json(&mut writer, &HostMessage::Hello(Hello::default()))?;
        let RunnerMessage::Ready(ready) = CODEC.read_json(&mut reader)? else {
            bail!("expected Ready")
        };
        let handshake = Handshake::after_ready(&ready).context("expected Postcard")?;
        let expected = if missing_event {
            assert!(ready.supports("workers"));
            let mut offer: Json = CODEC.read_json(&mut handshake.offer()?.as_slice())?;
            offer["PostcardMessages"]["revisions"]
                .as_array_mut()
                .unwrap()
                .retain(|r| !(300..500).contains(&r["id"].as_u64().unwrap()));
            let frame = CODEC.encode_json(&offer)?;
            writer.write_all(&frame)?;
            let (selection, negotiated) = handshake.respond(&frame)?;
            assert_eq!(CODEC.read_payload(&mut reader)?, selection[4..]);
            let codec = Codec::Postcard(negotiated.context("expected selection")?);
            let mut init = initialize(true);
            init.role = Role::Worker(Worker {
                name: "echo".into(),
            });
            writer.write_all(&codec.encode_host(&HostMessage::Initialize(init))?)?;
            "lacks capability workers"
        } else {
            // Leave stdin open with the rest of the declared frame withheld.
            writer.write_all(&((2 * MAX_CONTROL) as u32).to_be_bytes())?;
            writer.write_all(&vec![b' '; MAX_CONTROL])?;
            "invalid startup frame"
        };
        assert_eq!(reader.read(&mut [0])?, 0);
        let mut log = String::new();
        Timed(child.pipes.stderr, end)
            .take(4096)
            .read_to_string(&mut log)?;
        assert!(log.contains(expected), "{log}");
        exited(child.supervisor, end, false)?;
    }
    Ok(())
}

#[test]
fn postcard_ready_accepts_an_old_hosts_large_json_initialize() -> Result<()> {
    use yinz_plugin_protocol::postcard::MAX_CONTROL;
    let mut peer = Peer::spawn(command("normal"));
    peer.send(HostMessage::Hello(Hello::default()))?;
    let RunnerMessage::Ready(ready) = peer.receive()? else {
        bail!("expected Ready")
    };
    assert!(ready.capabilities.iter().any(|cap| cap == CAPABILITY));
    let mut init = initialize(false);
    init.runner = Json::String("x".repeat(MAX_CONTROL));
    peer.send(HostMessage::Initialize(init))?;
    assert_eq!(
        peer.receive()?,
        RunnerMessage::Finished(Finished::success(2, Value::Unit))
    );
    peer.retire();
    Ok(())
}

#[test]
fn postcard_mixed_release_sdk_accepts_original_offer() -> Result<()> {
    use yinz_plugin_protocol::postcard::{Codec, Handshake, MAX_CONTROL};
    let child = ProcessSupervisor::spawn(command("normal"))?;
    let end = Instant::now() + Duration::from_secs(20);
    let mut writer = Timed(child.pipes.stdin, end);
    let mut reader = Timed(child.pipes.stdout, end);
    CODEC.write_json(&mut writer, &HostMessage::Hello(Hello::default()))?;
    let RunnerMessage::Ready(mut ready) = CODEC.read_json(&mut reader)? else {
        bail!("expected Ready")
    };
    // An older host ignores the second capability. The current SDK must
    // answer within the original limit and use the original Finished ID.
    assert!(ready
        .capabilities
        .iter()
        .any(|cap| cap == MESSAGE_CAPABILITY));
    ready.capabilities.retain(|cap| cap != MESSAGE_CAPABILITY);
    let host = Handshake::after_ready(&ready).context("missing original capability")?;
    writer.write_all(&host.offer()?)?;
    let response = FrameCodec::new(MAX_CONTROL).read_payload(&mut reader)?;
    let transcript = include_str!("../postcard/transcript.jsonl");
    assert_eq!(response, transcript.lines().nth(3).unwrap().as_bytes());
    let codec = Codec::Postcard(host.accept_payload(&response)?.context("declined offer")?);
    writer.write_all(&codec.encode_host(&HostMessage::Initialize(initialize(false)))?)?;
    assert_eq!(
        codec.decode_runner(&CODEC.read_payload(&mut reader)?)?,
        RunnerMessage::Finished(Finished::success(2, Value::Unit))
    );
    drop(writer);
    exited(child.supervisor, end, true)
}

#[test]
fn sdk_v1_lifecycle_one_host_call() -> Result<()> {
    let mut p = start("normal")?;
    assert_eq!(p.call(load())?, success(3, Value::Unit, true));
    assert_eq!(p.call(update())?, success(5, Value::Unit, true));
    assert_eq!(p.call(render())?, success(6, settled(), false));
    assert_eq!(p.call(Operation::Unload)?, success(7, Value::Unit, false));
    assert_eq!(
        p.call(Operation::UnloadStatus)?,
        success(8, status(), false)
    );
    assert_eq!(
        p.transcript,
        [
            ('>', 1),
            ('<', 1),
            ('>', 2),
            ('<', 2),
            ('>', 3),
            ('<', 3),
            ('>', 4),
            ('<', 4),
            ('>', 4),
            ('<', 5),
            ('>', 6),
            ('<', 6),
            ('>', 7),
            ('<', 7),
            ('>', 8),
            ('<', 8)
        ]
    );
    assert_eq!(
        p.turn(
            Operation::Cancel,
            Some(Actor {
                id: 1,
                generation: None
            }),
            Entry::Restore,
            Group::Continue
        )?,
        success(9, Value::Unit, false)
    );
    p.retire();
    Ok(())
}
#[test]
fn sdk_attachment_cleanup() -> Result<()> {
    let mut p = start("normal")?;
    let turn = |p: &mut Peer, op, a| p.turn(op, a, Entry::Enter, Group::Start);
    let old = Some(actor(0));
    let new = Some(actor(1));
    turn(&mut p, load(), old.clone())?;
    for a in [old.clone(), new.clone()] {
        assert_eq!(turn(&mut p, update(), a.clone())?.value, Ok(Value::Unit));
        assert_eq!(turn(&mut p, render(), a)?.value, Ok(settled()));
    }
    assert_eq!(
        turn(
            &mut p,
            Operation::RetireClient(Retire { client: actor(0) }),
            None
        )?
        .value,
        Ok(Value::Unit)
    );
    assert_eq!(
        turn(&mut p, render(), old.clone())?.value,
        Ok(Value::Frame("absent".into()))
    );
    assert_eq!(turn(&mut p, render(), new.clone())?.value, Ok(settled()));
    assert_eq!(
        turn(&mut p, Operation::Unload, new.clone())?.value,
        Ok(Value::Unit)
    );
    assert_eq!(
        p.turn(update(), old.clone(), Entry::Enter, Group::Continue)?
            .value,
        Ok(Value::Unit)
    );
    assert_eq!(
        p.turn(Operation::UnloadStatus, None, Entry::Enter, Group::Continue)?
            .value,
        Ok(status())
    );
    assert!(p
        .turn(Operation::Cancel, old, Entry::Restore, Group::Continue)?
        .value
        .is_err());
    assert_eq!(
        p.turn(Operation::Cancel, new, Entry::Restore, Group::Continue)?
            .value,
        Ok(Value::Unit)
    );
    p.retire();
    Ok(())
}
fn output(p: &mut Peer) -> Result<Finished> {
    p.call(load())?;
    let f = p.call(update())?;
    assert_eq!(f.exchange_id, 5);
    assert_eq!(
        f.output,
        Port::Text(format!(
            "first line\ndirect {} tail",
            "x".repeat(256 * 1024)
        ))
    );
    assert_eq!(f.diagnostics, Port::Text("diagnostic\n".into()));
    p.hooks.live(p.io.diagnostics())?;
    assert_eq!(p.hooks.stderr, b"separate");
    Ok(f)
}
#[test]
fn sdk_stdout_stray_output() -> Result<()> {
    let mut p = start("stdout")?;
    let f = output(&mut p)?;
    assert_eq!(f.value, Ok(Value::Unit));
    assert!(f.loaded && f.render_requested);
    assert_eq!(p.call(render())?, success(6, settled(), false));
    p.retire();
    Ok(())
}
#[test]
fn sdk_panic_after_reply() -> Result<()> {
    let mut p = start("panic")?;
    let f = output(&mut p)?;
    assert!(!f.loaded && !f.render_requested);
    assert!(f.value.unwrap_err().contains("after callback"));
    let next = p.call(render())?;
    assert_eq!(next.exchange_id, 6);
    assert!(next.value.unwrap_err().contains("quarantined"));
    assert_eq!(next.output, Port::default());
    assert_eq!(next.diagnostics, Port::default());
    p.retire();
    Ok(())
}

// Wait on the marker independently of any stdout transfer. live() runs
// without the supervisor lock, so interruption can retire synchronously.
pub(super) struct Waiting {
    owner: RetirementHandle,
    interrupt: bool,
    triggered: bool,
    report: Option<Retirement>,
}
impl Waiting {
    pub(super) fn trigger(&mut self) -> Result<bool> {
        if !self.triggered {
            ensure!(!self.owner.stopped() && self.owner.running()?.is_none());
            self.triggered = true;
            if self.interrupt {
                self.report = Some(self.owner.retire())
            }
        }
        Ok(!self.interrupt)
    }
}
fn kill_waiting(interrupt: bool) -> Result<()> {
    let mut p = start("wait")?;
    p.begin(update(), Some(actor(1)), Entry::Enter, Group::Start)?;
    p.hooks.waiting = Some(Waiting {
        owner: p.owner.clone(),
        interrupt,
        triggered: false,
        report: None,
    });
    let failure = p.io.receive(p.deadline, &mut p.hooks).unwrap_err();
    let mut waiting = p.hooks.waiting.take().unwrap();
    assert!(waiting.triggered);
    assert_eq!(p.hooks.stderr, b"waiting!");
    let mut report = if interrupt {
        assert!(
            matches!(failure, AttachedError::Interrupted)
                || matches!(failure,AttachedError::Exited(s) if s.signal()==Some(libc::SIGKILL)),
            "{failure:?}"
        );
        waiting.report.take().context("missing retirement")?
    } else {
        assert!(matches!(failure, AttachedError::Deadline), "{failure:?}");
        assert!(p.hooks.expired && !p.owner.stopped());
        p.owner.retire()
    };
    while matches!(report.outcome, RetirementOutcome::Pending(_)) {
        ensure!(Instant::now() < p.deadline, "pending retirement");
        report = p.owner.retire();
    }
    assert!(matches!(report.initial_group, SignalOutcome::Sent));
    assert!(matches!(
        report.final_group,
        SignalOutcome::Sent | SignalOutcome::Missing
    ));
    assert!(
        matches!(report.outcome,RetirementOutcome::Reaped(s) if s.signal()==Some(libc::SIGKILL))
    );
    assert!(p.owner.stopped() && p.state.is_none());
    assert_eq!(
        p.owner.reaped_status().unwrap().signal(),
        Some(libc::SIGKILL)
    );
    assert!(p.io.pending().is_empty());
    assert_eq!(p.io.cursor(), (0, 0, None));
    assert_eq!(p.io.pipes().1.read(&mut [0])?, 0);
    p.hooks.expired = false;
    let m = HostMessage::Call(Call {
        generation: 7,
        exchange_id: 4,
        actor: Some(actor(1)),
        entry: Entry::Enter,
        group: Group::Start,
        operation: Operation::Tick,
    });
    let result = p.io.send(
        &CODEC.encode_json(&m)?[4..],
        Instant::now() + Duration::from_secs(30),
        &mut p.hooks,
    );
    assert!(
        matches!(
            result,
            Err(AttachedError::Interrupted | AttachedError::Exited(_))
        ),
        "{result:?}"
    );
    Ok(())
}
#[test]
fn sdk_deadline_kills_waiting_hook() -> Result<()> {
    kill_waiting(false)
}
#[test]
fn sdk_interrupt_reaps_runner() -> Result<()> {
    kill_waiting(true)
}

// Direct supervisor pipes let the test close just stdin, leaving the
// runner alive to reap its helper after observing frame EOF.
fn bounded<T>(
    fd: RawFd,
    events: i16,
    end: Instant,
    mut action: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    loop {
        let ms = end.saturating_duration_since(Instant::now()).as_millis();
        if ms == 0 {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "runner I/O deadline",
            ));
        }
        let mut f = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        // SAFETY: the caller keeps the borrowed fd open. One initialized pollfd.
        if unsafe { libc::poll(&mut f, 1, ms.min(i32::MAX as u128) as i32) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        match action() {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                continue
            },
            other => return other,
        }
    }
}
struct Timed<T>(T, Instant);
impl<T: Read + AsRawFd> Read for Timed<T> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        bounded(self.0.as_raw_fd(), libc::POLLIN, self.1, || self.0.read(b))
    }
}
impl<T: Write + AsRawFd> Write for Timed<T> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        bounded(self.0.as_raw_fd(), libc::POLLOUT, self.1, || {
            self.0.write(b)
        })
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
fn exited(mut owner: ProcessSupervisor, end: Instant, ok: bool) -> Result<()> {
    while matches!(owner.status()?, ProcessStatus::Running) {
        ensure!(Instant::now() < end, "runner did not exit");
        std::thread::yield_now();
    }
    loop {
        match owner.retire().outcome {
            RetirementOutcome::Pending(_) if Instant::now() < end => continue,
            RetirementOutcome::Reaped(s) => {
                assert_eq!(s.code(), Some(if ok { 0 } else { 1 }));
                return Ok(());
            },
            other => bail!("runner cleanup: {other:?}"),
        }
    }
}
fn terminal(reader: &mut impl Read, s: &mut Session) -> Result<Finished> {
    let RunnerMessage::Finished(mut f) = CODEC.read_json(reader)? else {
        bail!("expected Finished")
    };
    s.finish(&mut f)?;
    Ok(f)
}
#[test]
fn sdk_inherited_stdio_cleanup() -> Result<()> {
    let temp = tempfile::Builder::new().prefix("sdk").tempdir_in("/tmp")?;
    let path = temp.path().join("ready");
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    let mut cmd = command("inherited");
    cmd.env("SDK_BARRIER", path);
    let child = ProcessSupervisor::spawn(cmd)?;
    let end = Instant::now() + Duration::from_secs(25);
    let mut writer = Timed(child.pipes.stdin, end);
    let mut reader = Timed(child.pipes.stdout, end);
    let hello = Hello::default();
    CODEC.write_json(&mut writer, &HostMessage::Hello(hello.clone()))?;
    let RunnerMessage::Ready(r) = CODEC.read_json(&mut reader)? else {
        bail!("expected Ready")
    };
    let mut s = Session::negotiate(&hello, r)?;
    ready(&s);
    let init = initialize(false);
    s.initialize(&init)?;
    CODEC.write_json(&mut writer, &HostMessage::Initialize(init))?;
    assert_eq!(
        terminal(&mut reader, &mut s)?,
        Finished::success(2, Value::Unit)
    );
    let send =
        |writer: &mut Timed<std::process::ChildStdin>, s: &mut Session, operation| -> Result<()> {
            let c = Call {
                exchange_id: s.next_id()?,
                generation: 7,
                actor: Some(actor(1)),
                entry: Entry::Enter,
                group: Group::Start,
                operation,
            };
            s.call(&c)?;
            CODEC.write_json(writer, &HostMessage::Call(c))?;
            Ok(())
        };
    send(&mut writer, &mut s, load())?;
    assert_eq!(
        terminal(&mut reader, &mut s)?,
        success(3, Value::Unit, true)
    );
    send(&mut writer, &mut s, update())?;
    let RunnerMessage::HostCall(c) = CODEC.read_json(&mut reader)? else {
        bail!("expected callback")
    };
    assert!(s.host_call(&c)?);
    assert_eq!(
        c,
        HostCall {
            exchange_id: 4,
            actor: Some(Some(actor(1))),
            permission_id: None,
            command: json!("GetPluginIds")
        }
    );
    let (stream, _) = bounded(listener.as_raw_fd(), libc::POLLIN, end, || {
        listener.accept()
    })?;
    stream.set_nonblocking(true)?;
    let mut barrier = Timed(stream, end);
    let mut ack = [0];
    barrier.read_exact(&mut ack)?;
    assert_eq!(ack, *b"R");
    let reply = HostReply {
        exchange_id: 4,
        next_id: 5,
        reply: Ok(encode_host_reply(&CommandType::GetPluginIds, plugin_ids())?),
    };
    s.reply(&reply)?;
    CODEC.write_json(&mut writer, &HostMessage::HostReply(reply))?;
    assert_eq!(
        terminal(&mut reader, &mut s)?,
        Finished {
            output: Port::Text("from child".into()),
            ..success(5, Value::Unit, true)
        }
    );
    send(&mut writer, &mut s, render())?;
    assert_eq!(terminal(&mut reader, &mut s)?, success(6, settled(), false));
    drop(writer);
    assert_eq!(reader.read(&mut [0])?, 0);
    assert_eq!(
        barrier.0.read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    barrier.write_all(b"X")?;
    exited(child.supervisor, end, true)
}
#[test]
fn sdk_setup_and_bad_input() -> Result<()> {
    for mode in ["setup", "malformed", "surplus"] {
        let mut cmd = command(mode);
        if mode == "setup" {
            let null = std::fs::File::open("/dev/null")?;
            // SAFETY: only async-signal-safe dup2 and errno access after fork.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::dup2(null.as_raw_fd(), 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        let child = ProcessSupervisor::spawn(cmd)?;
        let end = Instant::now() + Duration::from_secs(20);
        let mut writer = Timed(child.pipes.stdin, end);
        match mode {
            "malformed" => writer.write_all(&[0, 0, 0, 1, 255])?,
            "surplus" => {
                let mut bytes = CODEC.encode_json(&HostMessage::Hello(Hello::default()))?;
                bytes.push(0);
                writer.write_all(&bytes)?;
            },
            _ => {},
        }
        drop(writer);
        assert_eq!(Timed(child.pipes.stdout, end).read(&mut [0])?, 0);
        let mut log = String::new();
        Timed(child.pipes.stderr, end)
            .take(4096)
            .read_to_string(&mut log)?;
        assert!(
            log.contains(match mode {
                "setup" => "claim stdio",
                "surplus" => "surplus",
                _ => "Wire",
            }),
            "{log}"
        );
        exited(child.supervisor, end, false)?;
    }
    Ok(())
}

// This peer owns every grant and reply. A script step checks one entire
// terminal at the final grant, including empty ports on pure operations.
mod script {
    use super::*;
    use yinz_plugin_protocol::{encode_command, encode_event};
    use yinz_types::{
        data::{Event as E, EventType, PermissionType, PluginCommand as C},
        pick::{PickCommand, PickKind, PickOptions},
        units::FractionalSeconds,
    };
    pub(super) struct Ack(pub u8, pub C, pub Option<String>);
    pub(super) fn ack(a: u8, c: C) -> Ack {
        Ack(a, c, None)
    }
    pub(super) fn sub(a: u8, e: EventType) -> Ack {
        ack(a, C::Subscribe([e].into()))
    }
    pub(super) fn unsub(a: u8, e: EventType) -> Ack {
        ack(a, C::Unsubscribe([e].into()))
    }
    pub(super) fn write(a: u8, n: u8) -> Ack {
        ack(a, C::Write(vec![n]))
    }
    pub(super) fn token(n: u8) -> String {
        format!("yinz.sdk:7:{n}")
    }
    pub(super) fn request(a: u8, n: u8) -> Ack {
        ack(
            a,
            C::RunCommand(
                vec!["inert".into()],
                Default::default(),
                "/".into(),
                [("yinz.sdk.request".into(), token(n))].into(),
                None,
                None,
            ),
        )
    }
    pub(super) fn pick(a: u8, n: u8) -> Ack {
        ack(
            a,
            C::Pick(PickCommand::Start {
                request_id: token(n),
                options: PickOptions {
                    kind: PickKind::File,
                    roots: None,
                    extensions: None,
                    hidden: None,
                    timeout_ms: None,
                },
            }),
        )
    }
    pub(super) fn permit(a: u8, n: u8) -> Ack {
        Ack(
            a,
            C::RequestPluginPermissions(vec![PermissionType::ReadApplicationState]),
            Some(token(n)),
        )
    }
    pub(super) fn event(e: E) -> Operation {
        Operation::Update(Event {
            event: encode_event(&e).unwrap(),
        })
    }
    pub(super) fn message(tag: &str, text: &str) -> Operation {
        event(E::CustomMessage(tag.into(), text.into()))
    }
    pub(super) fn result(n: u8) -> Operation {
        event(E::RunCommandResult(
            Some(0),
            vec![255],
            vec![],
            [("yinz.sdk.request".into(), token(n))].into(),
        ))
    }
    pub(super) fn timer() -> Operation {
        event(E::Timer(FractionalSeconds::new(0.0)))
    }
    pub(super) fn arm() -> Ack {
        ack(1, C::SetTimeout(FractionalSeconds::new(0.0)))
    }
    pub(super) fn ordinary() -> Operation {
        event(E::PermissionRequestResult(PermissionStatus::Granted))
    }
    pub(super) struct Script(Peer);
    impl Script {
        pub(super) fn start() -> Result<Self> {
            let mut p = start("deferred")?;
            assert_eq!(
                p.turn(load(), Some(actor(1)), Entry::Enter, Group::Start)?,
                success(3, Value::Unit, true)
            );
            Ok(Self(p))
        }
        pub(super) fn step(
            &mut self,
            a: u8,
            op: Operation,
            commands: Vec<Ack>,
            value: Value,
            dirty: bool,
            output: &str,
        ) -> Result<()> {
            let entry = if matches!(
                op,
                Operation::Cancel | Operation::PermissionResult(_) | Operation::Tick
            ) {
                Entry::Restore
            } else {
                Entry::Enter
            };
            let group = if matches!(op, Operation::Unload | Operation::Render(_)) {
                Group::Start
            } else {
                Group::Continue
            };
            let mut s = self.0.begin(op, (a != 0).then(|| actor(a)), entry, group)?;
            for Ack(owner, command, permission_id) in commands {
                let RunnerMessage::HostCall(c) = self.0.receive()? else {
                    bail!("expected {command:?}")
                };
                let kind = CommandType::from(&command);
                assert_eq!(
                    c,
                    HostCall {
                        exchange_id: s.current(),
                        actor: Some(Some(actor(owner))),
                        permission_id,
                        command: encode_command(command)?
                    }
                );
                assert!(s.host_call(&c)?);
                let value = if kind == CommandType::Pick {
                    TypedReply::Pick(None)
                } else {
                    TypedReply::Unit(())
                };
                let reply = HostReply {
                    exchange_id: c.exchange_id,
                    next_id: s.next_id()?,
                    reply: Ok(encode_host_reply(&kind, value)?),
                };
                s.reply(&reply)?;
                self.0.send(HostMessage::HostReply(reply))?;
            }
            let message = self.0.receive()?;
            let RunnerMessage::Finished(mut f) = message else {
                bail!("unexpected {message:?}")
            };
            s.finish(&mut f)?;
            assert_eq!(
                f,
                Finished {
                    output: Port::Text(output.into()),
                    ..success(s.current(), value, dirty)
                }
            );
            self.0.state = Some(s);
            Ok(())
        }
        pub(super) fn set(&mut self, text: &str) -> Result<()> {
            self.step(1, message("render", text), vec![], Value::Unit, true, "")
        }
        pub(super) fn draw(&mut self, text: &str, hook: &str) -> Result<()> {
            let output = if hook.is_empty() {
                String::new()
            } else {
                format!("render/{hook}")
            };
            self.step(
                1,
                render(),
                vec![],
                Value::Frame(text.into()),
                matches!(hook, "now" | "over"),
                &output,
            )
        }
        pub(super) fn pending(&mut self, n: u8, label: &str) -> Result<()> {
            self.step(
                1,
                render(),
                vec![sub(1, EventType::RunCommandResult), request(1, n)],
                Value::Frame("F".into()),
                false,
                &format!("render/{label}"),
            )
        }
        pub(super) fn settle(&mut self, n: u8) -> Result<()> {
            self.step(
                2,
                result(n),
                vec![unsub(1, EventType::RunCommandResult)],
                Value::Unit,
                true,
                "update/",
            )
        }
        pub(super) fn failed_tick(&mut self) -> Result<()> {
            let id = self.0.state.as_ref().unwrap().next_id()?;
            let f = self.0.turn(
                Operation::Tick,
                Some(actor(2)),
                Entry::Restore,
                Group::Continue,
            )?;
            assert_eq!(
                f,
                Finished {
                    value: Err("SDK: once".into()),
                    ..Finished::success(id, Value::Unit)
                }
            );
            Ok(())
        }
        pub(super) fn finish(mut self) {
            assert!(self.0.hooks.stderr.is_empty());
            self.0.retire();
        }
    }
}

#[test]
fn sdk_deferred_delivery() -> Result<()> {
    use script::*;
    use yinz_types::data::EventType::RunCommandResult;
    let mut p = Script::start()?;
    p.step(
        1,
        message("run", "1"),
        vec![sub(1, RunCommandResult), request(1, 1)],
        Value::Unit,
        false,
        "",
    )?;
    p.step(
        2,
        message("run", "2"),
        vec![request(2, 2)],
        Value::Unit,
        false,
        "",
    )?;
    p.step(
        1,
        result(2),
        vec![write(2, 2), write(2, 12)],
        Value::Unit,
        true,
        "update/",
    )?;
    p.step(
        2,
        result(1),
        vec![write(1, 1), write(1, 11), unsub(1, RunCommandResult)],
        Value::Unit,
        true,
        "update/",
    )?;
    p.step(
        1,
        message("permissions", ""),
        (5..=8).map(|id| permit(1, id)).collect(),
        Value::Unit,
        false,
        "",
    )?;
    p.step(2, ordinary(), vec![], Value::Unit, false, "ordinary")?;
    for (id, outcome) in [
        (5, Ok(PermissionStatus::Granted)),
        (6, Ok(PermissionStatus::Denied)),
        (7, Err("failed".into())),
    ] {
        let text = format!("private/{outcome:?}");
        p.step(
            2,
            Operation::PermissionResult(Permission {
                id: token(id),
                outcome,
            }),
            vec![write(1, 20)],
            Value::Unit,
            false,
            &text,
        )?;
    }
    p.finish();
    let mut p = Script::start()?;
    p.draw("now", "now")?;
    p.set("F")?;
    p.draw("F", "F")?;
    p.set("over")?;
    p.draw("over", "over")?;
    p.finish();
    // Each result requests a render for both shared attachments. Neither
    // render may start another command or re-enter the hook.
    let mut p = Script::start()?;
    p.set("X")?;
    p.step(
        1,
        render(),
        vec![sub(1, RunCommandResult), request(1, 1)],
        Value::Unchanged,
        false,
        "render/X",
    )?;
    p.step(
        2,
        render(),
        vec![request(2, 2)],
        Value::Unchanged,
        false,
        "render/X",
    )?;
    p.step(1, result(1), vec![], Value::Unit, true, "update/")?;
    p.draw("X", "")?;
    p.step(2, render(), vec![], Value::Unchanged, false, "")?;
    p.step(
        2,
        result(2),
        vec![unsub(2, RunCommandResult)],
        Value::Unit,
        true,
        "update/",
    )?;
    p.draw("X", "")?;
    p.step(2, render(), vec![], Value::Frame("X".into()), false, "")?;
    p.finish();
    // Each batch has exactly the Render grants below. Nothing supplies an
    // extra Tick between settlement and publication.
    for sequence in 0..3 {
        let mut p = Script::start()?;
        p.set("F")?;
        p.draw("F", "F")?;
        p.set("X")?;
        p.pending(1, "X")?;
        if sequence == 2 {
            p.step(2, message("refresh", "Y"), vec![], Value::Unit, true, "")?;
            p.draw("F", "")?;
        }
        p.settle(1)?;
        match sequence {
            0 => {
                p.draw("X", "")?;
                p.draw("X", "")?;
            },
            1 => {
                p.set("ready-Y")?;
                p.draw("ready-Y", "ready-Y")?;
            },
            _ => {
                p.pending(2, "Y")?;
                p.settle(2)?;
                p.draw("Y", "")?;
                p.draw("Y", "")?;
            },
        }
        p.step(
            0,
            Operation::RetireClient(Retire { client: actor(1) }),
            vec![],
            Value::Unit,
            false,
            "",
        )?;
        let n = if sequence == 2 { 3 } else { 2 };
        p.set("X")?;
        p.step(
            1,
            render(),
            vec![sub(1, RunCommandResult), request(1, n)],
            Value::Unchanged,
            false,
            "render/X",
        )?;
        p.step(
            0,
            Operation::RetireClient(Retire { client: actor(1) }),
            vec![],
            Value::Unit,
            false,
            "",
        )?;
        p.step(
            2,
            result(n),
            vec![unsub(1, RunCommandResult)],
            Value::Unit,
            true,
            "update/",
        )?;
        p.finish();
    }
    Ok(())
}

#[test]
fn sdk_retirement_releases_permission_wait() -> Result<()> {
    use script::*;
    use yinz_types::data::PluginCommand;

    let mut p = Script::start()?;
    p.set("ready")?;
    p.step(
        2,
        render(),
        vec![],
        Value::Frame("ready".into()),
        false,
        "render/ready",
    )?;
    for (a, id) in [(2, 1), (1, 2)] {
        p.step(
            a,
            message("permission", "resumed"),
            vec![permit(a, id)],
            Value::Unit,
            false,
            "",
        )?;
    }
    p.step(
        0,
        Operation::RetireClient(Retire { client: actor(2) }),
        vec![],
        Value::Unit,
        false,
        "",
    )?;
    let resumed = PluginCommand::CliPipeOutput("permission".into(), "resumed".into());
    for (a, id, commands) in [(2, 1, vec![]), (1, 2, vec![ack(1, resumed)])] {
        p.step(
            a,
            Operation::PermissionResult(Permission {
                id: token(id),
                outcome: Ok(PermissionStatus::Granted),
            }),
            commands,
            Value::Unit,
            false,
            "private/",
        )?;
    }
    p.finish();
    Ok(())
}

#[test]
fn sdk_deferred_cleanup() -> Result<()> {
    use script::*;
    use yinz_types::data::EventType::{PickResult, RunCommandResult, Timer};
    let mut p = Script::start()?;
    p.step(
        1,
        message("sleep", ""),
        vec![sub(1, Timer), arm()],
        Value::Unit,
        false,
        "",
    )?;
    p.step(
        2,
        timer(),
        vec![write(1, 30), unsub(1, Timer)],
        Value::Unit,
        false,
        "timer",
    )?;
    p.step(2, timer(), vec![], Value::Unit, false, "timer")?;
    p.step(1, message("fail", ""), vec![], Value::Unit, false, "")?;
    p.failed_tick()?;
    p.step(2, Operation::Tick, vec![], Value::Unit, true, "")?;
    p.step(2, Operation::Tick, vec![], Value::Unit, false, "")?;
    p.finish();
    let mut p = Script::start()?;
    p.step(
        1,
        message("pick", ""),
        vec![sub(1, PickResult), pick(1, 1)],
        Value::Unit,
        false,
        "",
    )?;
    p.step(
        2,
        message("cleanup", ""),
        vec![sub(2, RunCommandResult), request(2, 2)],
        Value::Unit,
        false,
        "",
    )?;
    p.step(1, Operation::Unload, vec![], Value::Unit, false, "marked")?;
    for _ in 0..2 {
        p.step(
            0,
            Operation::UnloadStatus,
            vec![],
            Value::Status(Status { finished: false }),
            false,
            "",
        )?;
    }
    p.step(
        2,
        result(2),
        vec![write(2, 40), unsub(2, RunCommandResult)],
        Value::Unit,
        true,
        "update/command/drop-command",
    )?;
    p.step(0, Operation::UnloadStatus, vec![], status(), false, "")?;
    p.step(
        1,
        Operation::Cancel,
        vec![unsub(1, PickResult)],
        Value::Unit,
        false,
        "drop-pick",
    )?;
    p.finish();
    Ok(())
}

#[path = "binary_peers.rs"]
mod binary_peers;
