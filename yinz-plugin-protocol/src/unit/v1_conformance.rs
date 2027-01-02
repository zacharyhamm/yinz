#![cfg(any(target_os = "linux", target_os = "macos"))]
#![forbid(unsafe_code)]

#[path = "v1_conformance/sdk.rs"]
mod sdk;
use anyhow::{anyhow, bail, ensure, Context, Result};
use std::{
    io::Read,
    process::Command,
    time::{Duration, Instant},
};
use yinz_plugin_protocol::{
    encode_host_reply,
    exchange::{
        AttachedExchange, DiagnosticPipe, FrameExchange, OrderedHooks, RetirementHandle, Transfer,
    },
    v1::*,
    TypedReply,
};
use yinz_types::{
    data::{CommandType, PluginIds},
    internal_ids::{ClientId, HostId, PluginId, ProcessId},
};

#[derive(Default)]
struct Hooks {
    stderr: Vec<u8>,
    expire: bool,
    expired: bool,
    waiting: Option<sdk::Waiting>,
    /// How many waits ended because the runner's stderr was ready.
    stderr_wakes: usize,
}
impl OrderedHooks for Hooks {
    fn live(&mut self, pipe: DiagnosticPipe<'_>) -> Result<()> {
        for _ in 0..16 {
            let mut buf = [0; 4096];
            match pipe.stderr.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => self
                    .stderr
                    .extend_from_slice(&buf[..n.min(8 - self.stderr.len())]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            }
        }
        if self.stderr == b"waiting!"
            && let Some(waiting) = &mut self.waiting
        {
            self.expired = waiting.trigger()?;
        }
        Ok(())
    }
    fn observe(&mut self, event: Transfer<'_>) -> Result<()> {
        if self.expire && matches!(event, Transfer::Read(_, Ok(1), _)) {
            self.expired = true
        }
        if let Transfer::Poll(writing, [stdin, stdout, stderr], ..) = event {
            // The guest's stdin is writable almost always. A wait for its reply that watches it
            // never sleeps, and neither does a write that watches output nobody reads yet.
            let unread = if writing { stdout } else { stdin };
            ensure!(unread.revents == 0, "a wait watched a pipe it does not use");
            self.stderr_wakes += usize::from(stderr.revents != 0);
        }
        Ok(())
    }
    fn now(&self) -> Instant {
        Instant::now() + Duration::from_secs(if self.expired { 60 } else { 0 })
    }
}
struct Peer {
    io: AttachedExchange,
    owner: RetirementHandle,
    hooks: Hooks,
    state: Option<Session>,
    deadline: Instant,
    transcript: Vec<(char, u64)>,
}
impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.owner.retire();
    }
}
impl Peer {
    fn new(mode: &str) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_v1_runner"));
        command.arg(mode);
        Self::spawn(command)
    }
    fn spawn(command: Command) -> Self {
        let (io, owner) = FrameExchange::spawn_ordered(command, CODEC)
            .unwrap()
            .attach()
            .unwrap();
        assert!(owner.inspect(|c| c.id()) > 0);
        Self {
            io,
            owner,
            hooks: Hooks::default(),
            state: None,
            deadline: Instant::now() + Duration::from_secs(30),
            transcript: vec![],
        }
    }
    fn send(&mut self, m: HostMessage) -> Result<()> {
        let id = match &m {
            HostMessage::Hello(h) => h.exchange_id,
            HostMessage::Initialize(i) => i.exchange_id,
            HostMessage::Call(c) => c.exchange_id,
            HostMessage::HostReply(r) => r.exchange_id,
        };
        let bytes = CODEC.encode_json(&m)?;
        self.io
            .boundary(self.deadline, &mut self.hooks)
            .map_err(|e| anyhow!("{e:?}"))?;
        self.io
            .send(&bytes[4..], self.deadline, &mut self.hooks)
            .map_err(|e| anyhow!("{e:?}"))?;
        self.transcript.push(('>', id));
        Ok(())
    }
    fn receive(&mut self) -> Result<RunnerMessage> {
        let bytes = self
            .io
            .receive(self.deadline, &mut self.hooks)
            .map_err(|e| anyhow!("{e:?}"))?;
        let m =
            serde_json::from_slice(&bytes).with_context(|| Hello::default().diagnostic(&bytes))?;
        let id = match &m {
            RunnerMessage::Ready(r) => r.exchange_id,
            RunnerMessage::HostCall(c) => c.exchange_id,
            RunnerMessage::Finished(f) => f.exchange_id,
        };
        self.io
            .boundary(self.deadline, &mut self.hooks)
            .map_err(|e| anyhow!("{e:?}"))?;
        self.transcript.push(('<', id));
        Ok(m)
    }
    fn start(&mut self, worker: bool) -> Result<Finished> {
        let hello = Hello::default();
        self.send(HostMessage::Hello(hello.clone()))?;
        let RunnerMessage::Ready(r) = self.receive().with_context(|| hello.diagnostic(&[]))? else {
            bail!("expected Ready")
        };
        let context = hello.diagnostic(&serde_json::to_vec(&RunnerMessage::Ready(r.clone()))?);
        let mut s = Session::negotiate(&hello, r).context(context)?;
        assert!(!s.ready().supports("unknown"));
        let init = initialize(worker);
        s.initialize(&init)?;
        self.deadline = Instant::now() + Duration::from_secs(30);
        self.send(HostMessage::Initialize(init))?;
        let RunnerMessage::Finished(mut f) = self.receive()? else {
            bail!("expected Finished")
        };
        s.finish(&mut f)?;
        self.state = Some(s);
        Ok(f)
    }
    fn call(&mut self, operation: Operation) -> Result<Finished> {
        let actor = (!matches!(
            operation,
            Operation::DescribeNames | Operation::UnloadStatus
        ))
        .then_some(Actor {
            id: 1,
            generation: None,
        });
        self.turn(operation, actor, Entry::Enter, Group::Start)
    }
    fn begin(
        &mut self,
        operation: Operation,
        actor: Option<Actor>,
        entry: Entry,
        group: Group,
    ) -> Result<Session> {
        self.deadline = Instant::now() + Duration::from_secs(30);
        let mut s = self.state.clone().context("retired runner")?;
        let c = Call {
            exchange_id: s.next_id()?,
            generation: 7,
            actor,
            entry,
            group,
            operation,
        };
        s.call(&c)?;
        self.state = None;
        self.send(HostMessage::Call(c))?;
        Ok(s)
    }
    fn turn(
        &mut self,
        operation: Operation,
        actor: Option<Actor>,
        entry: Entry,
        group: Group,
    ) -> Result<Finished> {
        let mut s = self.begin(operation, actor.clone(), entry, group)?;
        loop {
            match self.receive()? {
                RunnerMessage::HostCall(c) => {
                    let allowed = s.host_call(&c)?;
                    if allowed {
                        ensure!(
                            c.actor == Some(actor.clone()) && c.permission_id.is_none(),
                            "callback scope"
                        );
                    }
                    let reply = HostReply {
                        exchange_id: c.exchange_id,
                        next_id: s.next_id()?,
                        reply: if allowed {
                            ensure!(c.command == json!("GetPluginIds"));
                            Ok(encode_host_reply(&CommandType::GetPluginIds, plugin_ids())?)
                        } else {
                            Err("forbidden".into())
                        },
                    };
                    s.reply(&reply)?;
                    self.send(HostMessage::HostReply(reply))?;
                    ensure!(allowed, "forbidden HostCall")
                },
                RunnerMessage::Finished(mut f) => {
                    s.finish(&mut f)?;
                    self.state = Some(s);
                    return Ok(f);
                },
                _ => bail!("unexpected Ready"),
            }
        }
    }
    fn retire(&mut self) {
        let _ = self.owner.retire();
        assert!(self.owner.reaped_status().is_some());
        assert!(self.owner.stopped());
        self.state = None;
        assert!(self.call(Operation::Tick).is_err());
    }
}
fn initialize(worker: bool) -> Initialize {
    Initialize {
        exchange_id: 2,
        plugin: Plugin {
            id: 3,
            generation: 7,
            location: RunPluginLocation::File("/entry".into()),
        },
        role: if worker {
            Role::Worker(Worker {
                name: "jobs".into(),
            })
        } else {
            Role::Parent
        },
        entry: Some("/entry".into()),
        root: "/".into(),
        server: ServerMetadata {
            binary: "yinz".into(),
            session: None,
            incarnation: None,
        },
        runner: Json::Null,
    }
}
fn plugin_ids() -> TypedReply {
    TypedReply::PluginIds(PluginIds {
        plugin_id: PluginId::new(3),
        yinz_pid: ProcessId::new(20),
        initial_cwd: "/".into(),
        client_id: ClientId::new(1),
        hostname: "local".into(),
        host_id: HostId::new("host7"),
        max_session_name_bytes: Some(81),
        session_incarnation: None,
    })
}
fn render() -> Operation {
    Operation::Render(Render {
        rows: 3,
        columns: 4,
    })
}
#[test]
fn v1_lifecycle_one_host_call() -> Result<()> {
    let mut p = Peer::new("normal");
    p.start(false)?;
    p.call(Operation::Load(Load {
        configuration: json!({}),
        initial_render: true,
    }))?;
    p.call(Operation::Update(Event {
        event: json!("InputReceived"),
    }))?;
    assert_eq!(p.call(render())?.value, Ok(Value::Frame("settled".into())));
    p.call(Operation::Unload)?;
    assert_eq!(
        p.call(Operation::UnloadStatus)?.value,
        Ok(Value::Status(Status { finished: true }))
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
    p.retire();
    Ok(())
}
/// A closed pipe stays ready for good, so watching it would keep the host from ever sleeping.
#[test]
fn v1_closed_stderr_ends_only_one_wait() -> Result<()> {
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", r#"exec 2>/dev/null; exec "$0" normal"#])
        .arg(env!("CARGO_BIN_EXE_v1_runner"));
    let mut p = Peer::spawn(command);
    p.start(false)?;
    p.call(Operation::Load(Load {
        configuration: json!({}),
        initial_render: true,
    }))?;
    p.call(Operation::Unload)?;
    assert!(p.hooks.stderr_wakes <= 1, "{}", p.hooks.stderr_wakes);
    p.retire();
    Ok(())
}
#[test]
fn v1_manifest_discovery() {
    for pane in [false, true] {
        for names in [false, true] {
            let mut ready = Ready::fixture();
            assert!(!ready.supports("describe") && !ready.supports("describe-names"));
            if pane {
                ready.capabilities.push("describe".into());
            }
            if names {
                ready.capabilities.push("describe-names".into());
            }
            let session = Session::negotiate(&Hello::default(), ready).unwrap();
            assert_eq!(session.ready().supports("describe"), pane);
            assert_eq!(session.ready().supports("describe-names"), names);
        }
    }
}

#[test]
fn v1_worker_role() -> Result<()> {
    let mut p = Peer::new("worker");
    let init = p.start(true)?;
    assert_eq!(
        init.worker_init.unwrap().eval.output,
        Port::Text("module".into())
    );
    assert_eq!(init.output, Port::Text("bind".into()));
    assert!(p.call(render()).is_err());
    assert_eq!(
        p.call(Operation::Message(Message {
            name: "job".into(),
            payload: "x".into()
        }))?
        .busy,
        Some(false)
    );
    p.retire();
    Ok(())
}
#[test]
fn v1_deferred_render() -> Result<()> {
    let mut p = Peer::new("deferred");
    p.start(false)?;
    assert_eq!(p.call(render())?.value, Ok(Value::Unchanged));
    assert!(p.call(Operation::Tick)?.render_requested);
    assert_eq!(p.call(render())?.value, Ok(Value::Frame("settled".into())));
    p.retire();
    Ok(())
}
#[test]
fn v1_missing_capability() -> Result<()> {
    let mut p = Peer::new("missing");
    p.start(false)?;
    assert!(p.call(render()).unwrap_err().to_string().contains("render"));
    assert_eq!(p.transcript.len(), 4);
    p.call(Operation::Tick)?;
    p.retire();
    Ok(())
}
fn startup_failure(mode: &str, expected: &str) {
    let mut p = Peer::new(mode);
    let err = format!("{:#}", p.start(false).unwrap_err());
    assert!(
        err.contains("offers protocol [1]") && err.contains(expected),
        "{err}"
    );
    assert!(!p.transcript.contains(&('>', 2)));
    p.retire();
}
#[test]
fn v1_wrong_version() {
    startup_failure("version", "script 2 selected protocol 2")
}
#[test]
fn v1_invalid_ready() {
    startup_failure("malformed", "script 2 selected protocol 1");
    startup_failure("absent", "unknown")
}
fn fault(mode: &str, cause: &[&str]) {
    let mut p = Peer::new(mode);
    p.start(false).unwrap();
    p.hooks.expire = matches!(mode, "stall" | "stderr");
    if mode == "stale" {
        p.call(Operation::Tick).unwrap();
    }
    let op = if mode == "forbidden" {
        Operation::DescribeNames
    } else {
        Operation::Tick
    };
    let err = format!("{:#}", p.call(op).unwrap_err());
    assert!(cause.iter().any(|s| err.contains(s)), "{err}");
    if mode == "stderr" {
        assert_eq!(&p.hooks.stderr, b"short fi");
    }
    p.retire();
}
#[test]
fn v1_bounded_stall() {
    fault("stall", &["Deadline"])
}
#[test]
fn v1_oversize_header() {
    fault("size", &["PayloadTooLarge"])
}
#[test]
fn v1_bounded_stderr() {
    fault("stderr", &["Deadline"]);
    let mut p = Peer::new("excess");
    p.start(false).unwrap();
    p.call(Operation::Tick).unwrap();
    assert_eq!(&p.hooks.stderr, b"short fi");
    p.retire()
}
#[test]
fn manifest_worker_status_observes_exit() -> Result<()> {
    let mut peer = Peer::new("exit");
    peer.start(true)?;
    peer.owner.status().unwrap();
    peer.begin(
        Operation::Tick,
        Some(Actor {
            id: 1,
            generation: None,
        }),
        Entry::Enter,
        Group::Start,
    )?;
    // The peer exits normally on the first call. No further I/O drives retirement.
    while peer.owner.status().is_ok() {
        ensure!(Instant::now() < peer.deadline, "worker did not exit");
        std::thread::yield_now();
    }
    assert!(peer.owner.stopped());
    assert!(peer.owner.reaped_status().unwrap().success());
    peer.retire();
    Ok(())
}

#[test]
fn v1_mid_call_exit() {
    fault("exit", &["Exited", "Eof"])
}
#[test]
fn v1_forbidden_host_call() {
    fault("forbidden", &["forbidden HostCall"])
}
#[test]
fn v1_invalid_terminal() {
    fault("invalid", &["unexpected runner result"])
}
#[test]
fn v1_delayed_previous_turn() {
    fault("stale", &["unexpected runner grant"])
}
