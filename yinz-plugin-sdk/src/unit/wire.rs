use super::*;
use crate::{
    capture::Buffer,
    dispatch::Driver,
    lifecycle::{actor, load},
    testing::parent,
    Capabilities, Host,
};
use std::collections::VecDeque;

enum SelectionFailure {
    ShortWrite,
    Flush,
}

#[derive(Default)]
struct Pipe {
    input: VecDeque<u8>,
    pending: Vec<u8>,
    sent: Vec<RunnerMessage>,
    after_flush: VecDeque<Vec<u8>>,
    partial: bool,
    flush_error: bool,
    attempts: usize,
    until_surplus: Option<usize>,
    fail_selection: Option<SelectionFailure>,
}
impl Pipe {
    fn handshake() -> Self {
        Self {
            input: frame(HostMessage::Hello(Hello::default())).into(),
            after_flush: [frame(HostMessage::Initialize(parent()))].into(),
            ..Self::default()
        }
    }
}
fn frame(m: HostMessage) -> Vec<u8> {
    CODEC.encode_json(&m).unwrap()
}
impl Transport for Pipe {
    type Output = Buffer;
    fn capture(&self, n: usize) -> io::Result<Buffer> {
        Ok(Buffer::new(n))
    }
    fn boundary(&mut self) -> io::Result<()> {
        if !self.input.is_empty() || self.until_surplus == Some(0) {
            return Err(io::Error::other("extra input"));
        }
        if let Some(n) = &mut self.until_surplus {
            *n -= 1;
        }
        Ok(())
    }
}
impl Read for Pipe {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = b.len().min(1);
        self.input.read(&mut b[..n])
    }
}
impl Write for Pipe {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.attempts += 1;
        if self.partial {
            if !self.pending.is_empty() {
                return Err(io::Error::other("short write"));
            }
            self.pending.push(b[0]);
            return Ok(1);
        }
        self.pending.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        if self.flush_error {
            return Err(io::Error::other("flush failed"));
        }
        self.sent
            .push(CODEC.read_json(&mut self.pending.as_slice()).unwrap());
        self.pending.clear();
        match self.fail_selection {
            Some(SelectionFailure::ShortWrite) => self.partial = true,
            Some(SelectionFailure::Flush) => self.flush_error = true,
            None => {},
        }
        self.input
            .extend(self.after_flush.pop_front().unwrap_or_default());
        Ok(())
    }
}
#[derive(Default)]
struct Probe {
    calls: usize,
    panic: bool,
    oversize: bool,
}
impl Plugin for Probe {
    const CAPABILITIES: Capabilities = Capabilities {
        pipe: true,
        ..Capabilities::NONE
    };
    fn update(&mut self, _: crate::Event, h: &mut Host<'_>) -> bool {
        self.calls += 1;
        if self.oversize {
            assert!(matches!(
                h.raw_json(json!("x".repeat(512))),
                Err(Error::Local(_))
            ));
        }
        let _ = h.get_plugin_ids();
        let _ = h.raw_json(Json::Null);
        assert!(!self.panic, "caught wire fault");
        false
    }
}
fn driver() -> Driver<Probe, Pipe> {
    Driver::start(Probe::default(), Pipe::handshake()).unwrap()
}
fn call(id: u64, op: Operation) -> Call {
    Call {
        exchange_id: id,
        generation: 1,
        actor: Some(actor(1)),
        group: Group::Start,
        entry: Entry::Enter,
        operation: op,
    }
}
fn update() -> Call {
    call(
        4,
        Operation::Update(Event {
            event: json!("InputReceived"),
        }),
    )
}
fn raw(bytes: &[u8]) -> Vec<u8> {
    let mut out = vec![];
    CODEC.write_payload(&mut out, bytes).unwrap();
    out
}
#[test]
fn sdk_invalid_turns_and_eof() {
    for input in [
        vec![],
        frame(HostMessage::Hello({
            let mut hello = Hello::default();
            hello.host.extensions.push("yinz-steel-native/1".into());
            hello
        })),
        frame(HostMessage::Call(update())),
    ] {
        let mut p = Pipe::handshake();
        p.input = input.into();
        assert!(Wire::open::<Probe>(p, false).is_err());
    }
    let mut p = Pipe::handshake();
    p.after_flush.clear();
    assert!(Wire::open::<Probe>(p, false).is_err());
    let mut d = driver();
    assert!(!d.step().unwrap());
    let tick = frame(HostMessage::Call(call(3, Operation::Tick)));
    for bytes in [tick[..2].to_vec(),tick[..tick.len()-1].to_vec(),[tick.as_slice(),&[0]].concat(),
        ((MAX_FRAME+1) as u32).to_be_bytes().to_vec(),raw(&[255]),raw(br#"{"Call":[3,1,null,"Tick"]}"#),
        raw(br#"{"Call":{"exchange_id":3,"exchange_id":3,"generation":1,"actor":{"id":1,"generation":null},"operation":"Tick"}}"#),
        raw(br#"{"Call":{"exchange_id":3,"generation":1,"actor":{"id":1,"generation":null},"operation":{"Tick":null}}}"#),
        raw(br#"{"Finished":{}}"#),frame(HostMessage::Initialize(parent())),frame(HostMessage::Hello(Hello::default()))]{
        let mut d=driver();
        d.wire.io.input=bytes.into();
        assert!(d.step().is_err());
        assert_eq!(d.wire.io.sent.len(),2);
    }
    let mut cases = vec![];
    for op in [
        Operation::DescribeNames,
        Operation::Describe(Configuration {
            configuration: json!({}),
        }),
        Operation::Message(Message {
            name: "m".into(),
            payload: String::new(),
        }),
        Operation::Event(Event { event: Json::Null }),
        Operation::Load(Load {
            configuration: json!({"bad":1}),
            initial_render: false,
        }),
    ] {
        cases.push(call(3, op));
    }
    for i in 0..5 {
        let mut c = update();
        c.exchange_id = 3;
        match i {
            0 => c.generation = 2,
            1 => c.actor = None,
            2 => c.actor.as_mut().unwrap().generation = Some("bad".into()),
            3 => c.group = Group::Continue,
            _ => c.entry = Entry::Restore,
        }
        cases.push(c);
    }
    for c in cases {
        let mut d = driver();
        d.wire.io.input = frame(HostMessage::Call(c)).into();
        assert!(d.step().is_err());
        assert_eq!(d.plugin.calls, 0);
        assert_eq!(d.wire.io.sent.len(), 2);
    }
    // Only the event of an update may be unknown.
    for (op, skipped) in [
        (Operation::Update(Event { event: Json::Null }), true),
        (
            Operation::Pipe(Delivery {
                message: Json::Null,
            }),
            false,
        ),
    ] {
        let mut d = driver();
        d.wire.io.input = frame(HostMessage::Call(call(3, op))).into();
        assert!(d.step().unwrap());
        assert!(
            matches!(d.wire.io.sent.last(),Some(RunnerMessage::Finished(f)) if f.value.is_ok() == skipped)
        );
        assert_eq!(d.plugin.calls, 0);
    }
}
#[test]
fn invalid_group_never_resets_balances() {
    for (op, entry) in [
        (Operation::Cancel, Entry::Enter),
        (load(false), Entry::Restore),
    ] {
        let mut d = driver();
        d.wire.io.input = frame(HostMessage::Call(call(3, Operation::Tick))).into();
        d.step().unwrap();
        d.budget.display = 1;
        d.budget.log = 2;
        let mut c = call(4, op);
        c.entry = entry;
        c.group = Group::Start;
        d.wire.io.input = frame(HostMessage::Call(c)).into();
        assert!(d.step().is_err());
        assert_eq!((d.budget.display, d.budget.log), (1, 2));
    }
}
fn loaded() -> Driver<Probe, Pipe> {
    let mut d = driver();
    d.wire.ceiling = 5;
    d.wire.io.input = frame(HostMessage::Call(call(3, load(false)))).into();
    d.step().unwrap();
    d.wire.io.input = frame(HostMessage::Call(update())).into();
    d
}
fn reply(id: u64, next: u64) -> Vec<u8> {
    frame(HostMessage::HostReply(HostReply {
        exchange_id: id,
        next_id: next,
        reply: Err("denied".into()),
    }))
}
#[test]
fn sdk_broken_reply_is_sticky() {
    for bytes in [
        vec![],
        reply(3, 5),
        reply(4, 4),
        reply(4, 6),
        reply(4, 0),
        reply(4, 5)[..6].to_vec(),
        [reply(4, 5), vec![0]].concat(),
        frame(HostMessage::Call(update())),
    ] {
        for panic in [true, false] {
            let mut d = loaded();
            d.plugin.panic = panic;
            d.wire.io.after_flush.push_back(bytes.clone());
            assert!(d.step().is_err());
            assert_eq!(d.wire.io.sent.len(), 4);
            assert_eq!(d.wire.io.attempts, 4);
            assert!(d.step().is_err());
            assert_eq!(d.plugin.calls, 1);
        }
    }
}
#[test]
fn sdk_last_grant_broken_exchange() {
    assert_eq!(successor(u64::MAX - 1, u64::MAX), Some(u64::MAX));
    assert_eq!(successor(u64::MAX, u64::MAX), None);
    for id in [0, 6] {
        let mut d = loaded();
        d.wire.io.after_flush.push_back(reply(4, 5));
        d.step().unwrap();
        assert_eq!(d.wire.session.current(), 5);
        d.wire.io.input = frame(HostMessage::Call(call(id, Operation::Tick))).into();
        assert!(d.step().is_err());
        assert_eq!(d.wire.io.sent.len(), 5);
    }
}
#[test]
fn sdk_unsent_and_partial_write() {
    let mut d = loaded();
    d.plugin.oversize = true;
    d.wire.limits.frame = 350;
    d.wire.io.after_flush.push_back(reply(4, 5));
    d.step().unwrap();
    assert!(
        matches!(&d.wire.io.sent[3],RunnerMessage::HostCall(c) if c.command==json!("GetPluginIds") && c.exchange_id==4)
    );
    assert!(
        matches!(&d.wire.io.sent[4],RunnerMessage::Finished(f) if f.value.is_ok() && f.exchange_id==5)
    );
    for partial in [true, false] {
        for panic in [true, false] {
            let mut d = loaded();
            d.plugin.panic = panic;
            d.wire.io.partial = partial;
            d.wire.io.flush_error = !partial;
            assert!(d.step().is_err());
            assert_eq!(d.wire.io.sent.len(), 3);
            assert_eq!(d.wire.io.attempts, if partial { 5 } else { 4 });
            assert!(d.step().is_err());
        }
    }
    let mut d = loaded();
    // Arrives after the read boundary, just before the callback write.
    d.wire.io.until_surplus = Some(1);
    assert!(d.step().is_err());
    assert_eq!(d.wire.io.sent.len(), 3);
    assert_eq!(d.plugin.calls, 1);
    for partial in [false, true] {
        let mut d = driver();
        d.wire.io.input = frame(HostMessage::Call(call(3, Operation::Tick))).into();
        d.wire.io.partial = partial;
        d.wire.io.flush_error = !partial;
        assert!(d.step().is_err());
        assert!(d.step().is_err());
        assert_eq!(d.wire.io.sent.len(), 2);
        assert_eq!(d.wire.io.attempts, if partial { 4 } else { 3 });
    }
}

impl Transport for &mut Pipe {
    type Output = Buffer;

    fn postcard(&self) -> bool {
        self.fail_selection.is_some()
    }

    fn capture(&self, n: usize) -> io::Result<Buffer> {
        Pipe::capture(self, n)
    }

    fn boundary(&mut self) -> io::Result<()> {
        Pipe::boundary(self)
    }
}

#[test]
fn postcard_incomplete_selection_never_reads_initialize_or_retries() {
    let host = Handshake::after_ready(&Ready {
        exchange_id: 1,
        version: VERSION,
        runner: Identity {
            name: "peer".into(),
            version: "1".into(),
        },
        capabilities: vec![CAPABILITY.into()],
    })
    .unwrap();
    let offer = host.offer().unwrap();
    let (selection, _) = host.respond(&offer).unwrap();
    for fault in [SelectionFailure::ShortWrite, SelectionFailure::Flush] {
        let mut pipe = Pipe::handshake();
        pipe.after_flush.push_front(offer.clone());
        pipe.fail_selection = Some(fault);
        assert!(Wire::open::<Probe>(&mut pipe, false).is_err());
        assert!(
            matches!(&pipe.sent[..], [RunnerMessage::Ready(r)] if r.capabilities.iter().any(|cap|cap == CAPABILITY))
        );
        assert_eq!(pipe.after_flush.len(), 1);
        assert!(pipe.input.is_empty());
        if pipe.partial {
            assert_eq!(pipe.pending, selection[..1]);
            assert_eq!(pipe.attempts, 3);
        } else {
            assert_eq!(pipe.pending, selection);
            assert_eq!(pipe.attempts, 2);
        }
    }
}

#[test]
fn worker_failed_bind_sends_one_idle_terminal() {
    let mut pipe = Pipe::handshake();
    let mut init = parent();
    init.role = Role::Worker(Worker {
        name: "missing".into(),
    });
    pipe.after_flush = [frame(HostMessage::Initialize(init))].into();
    assert!(Driver::start(crate::worker_tests::Parent::default(), &mut pipe).is_err());
    let [RunnerMessage::Ready(_), RunnerMessage::Finished(f)] = pipe.sent.as_slice() else {
        panic!("expected Ready and one terminal")
    };
    assert!(f.value.as_ref().unwrap_err().contains("unknown worker"));
    assert_eq!(f.busy, Some(false));
    let bind = f.worker_init.as_ref().unwrap();
    assert_eq!(bind.phase, Phase::Bind);
    assert_eq!(bind.eval.output, Port::default());
    assert_eq!(bind.eval.diagnostics, Port::default());
}
