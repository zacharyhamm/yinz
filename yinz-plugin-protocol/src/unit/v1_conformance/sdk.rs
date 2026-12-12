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
    supervisor::{ProcessStatus, ProcessSupervisor, Retirement, RetirementOutcome, SignalOutcome},
};

fn command(mode: &str) -> Command {
    let mut cmd = Command::new(
        std::env::var_os("YINZ_TEST_SDK_RUNNER")
            .expect("set YINZ_TEST_BUILD_SDK_RUNNER=1 in cargo x test"),
    );
    cmd.arg(mode);
    cmd
}
fn ready(s: &Session) {
    assert_eq!(s.ready().runner.name, "yinz-plugin-sdk");
    assert_eq!(s.ready().capabilities, ["render"]);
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
#[ignore = "requires retained SDK runner"]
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
#[ignore = "requires retained SDK runner"]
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
#[ignore = "requires retained SDK runner"]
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
#[ignore = "requires retained SDK runner"]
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
#[ignore = "requires retained SDK runner"]
fn sdk_deadline_kills_waiting_hook() -> Result<()> {
    kill_waiting(false)
}
#[test]
#[ignore = "requires retained SDK runner"]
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
#[ignore = "requires retained SDK runner"]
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
    let hello = Hello::new(false);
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
#[ignore = "requires retained SDK runner"]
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
                let mut bytes = CODEC.encode_json(&HostMessage::Hello(Hello::new(false)))?;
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
