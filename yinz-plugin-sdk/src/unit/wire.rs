use super::*;
use crate::{
    capture::Buffer,
    dispatch::Driver,
    lifecycle::{actor, load},
    palette::{self, Root, Values},
    protocol::postcard::Granted,
    testing::parent,
    Capabilities, CommandType, Host, PluginCommand, TypedReply,
};
use std::collections::VecDeque;

enum SelectionFailure {
    ShortWrite,
    Flush,
}

#[derive(Default)]
struct Pipe {
    codec: Codec,
    selection: Option<Vec<u8>>,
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
    fn postcard_peer(revision: u64, palette: bool) -> Self {
        let host = handshake();
        let mut offer: Json = CODEC
            .read_json(&mut host.offer().unwrap().as_slice())
            .unwrap();
        offer["PostcardOffer"]["revisions"]
            .as_array_mut()
            .unwrap()
            .retain(|r| r["revision"].as_u64().unwrap() <= revision && (palette || r["id"] != 15));
        Self::from_offer(host, offer)
    }
    fn messages(omit: Option<u64>) -> Self {
        let host = with_capabilities(vec![CAPABILITY.into(), MESSAGE_CAPABILITY.into()]);
        let mut offer: Json = CODEC
            .read_json(&mut host.offer().unwrap().as_slice())
            .unwrap();
        offer["PostcardMessages"]["revisions"]
            .as_array_mut()
            .unwrap()
            .retain(|row| row["id"].as_u64() != omit);
        Self::from_offer(host, offer)
    }
    fn from_offer(host: Handshake, offer: Json) -> Self {
        let offer = CODEC.encode_json(&offer).unwrap();
        let (selection, negotiated) = host.respond(&offer).unwrap();
        let codec = Codec::Postcard(negotiated.unwrap());
        let init = codec
            .encode_host(&HostMessage::Initialize(parent()))
            .unwrap();
        Self {
            codec,
            selection: Some(selection),
            after_flush: [offer, init].into(),
            ..Self::handshake()
        }
    }
    fn success(&mut self, id: u64, kind: CommandType, reply: TypedReply) {
        let success = Granted::new(kind, reply).unwrap();
        self.after_flush
            .push_back(self.codec.encode_success(id, id + 1, success).unwrap());
    }
}
fn frame(m: HostMessage) -> Vec<u8> {
    CODEC.encode_json(&m).unwrap()
}
impl Transport for Pipe {
    type Output = Buffer;
    fn postcard(&self) -> bool {
        self.selection.is_some()
    }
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
        if self.sent.is_empty() {
            self.sent
                .push(CODEC.read_json(&mut self.pending.as_slice()).unwrap());
        } else if let Some(selection) = self.selection.take() {
            assert_eq!(self.pending, selection);
        } else {
            let payload = CODEC.read_payload(&mut self.pending.as_slice()).unwrap();
            self.sent.push(self.codec.decode_runner(&payload).unwrap());
        }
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

fn handshake() -> Handshake {
    with_capabilities(vec![CAPABILITY.into()])
}
fn with_capabilities(capabilities: Vec<String>) -> Handshake {
    Handshake::after_ready(&Ready {
        exchange_id: 1,
        version: VERSION,
        runner: Identity {
            name: "peer".into(),
            version: "1".into(),
        },
        capabilities,
    })
    .unwrap()
}

#[test]
fn postcard_incomplete_selection_never_reads_initialize_or_retries() {
    let host = handshake();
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

fn loading<P: Plugin>(plugin: P, pipe: Pipe, configuration: Json) -> Driver<P, Pipe> {
    let mut driver = Driver::start(plugin, pipe).unwrap();
    let op = Operation::Load(Load {
        configuration,
        initial_render: false,
    });
    let pipe = &mut driver.wire.io;
    pipe.input = pipe
        .codec
        .encode_host(&HostMessage::Call(call(3, op)))
        .unwrap()
        .into();
    driver
}

#[test]
fn managed_palette_preflights_delivery_and_both_grants_before_subscribing() {
    struct Provider {
        explicit: bool,
        error: Option<Error>,
    }
    impl Plugin for Provider {
        const CAPABILITIES: Capabilities = Capabilities {
            palette: true,
            ..Capabilities::NONE
        };
        fn load(&mut self, _: Values, h: &mut Host<'_>) {
            if self.explicit {
                h.command(PluginCommand::Subscribe(
                    [crate::types::data::EventType::BeforeClose].into(),
                ))
                .unwrap();
            }
            self.error = palette::register(h, "id", "Title", Root::Static(vec![])).err();
        }
    }
    for revision in [1, 2] {
        for (palette, ceiling, explicit) in [
            (false, 5, false),
            (true, 4, false),
            (true, 5, false),
            (true, 5, true),
        ] {
            let mut d = loading(
                Provider {
                    explicit,
                    error: None,
                },
                Pipe::postcard_peer(revision, palette),
                json!({}),
            );
            d.wire.ceiling = ceiling;
            let pipe = &mut d.wire.io;
            let allowed = palette && ceiling == 5;
            if allowed {
                pipe.success(3, CommandType::Subscribe, TypedReply::Unit(()));
                pipe.success(4, CommandType::CommandPalette, TypedReply::Unit(()));
            }
            assert!(d.step().unwrap());
            let (terminal, calls) = d.wire.io.sent[2..].split_last().unwrap();
            assert!(
                matches!(terminal, RunnerMessage::Finished(f) if f.loaded && f.value.is_ok() && f.exchange_id == if allowed {5} else {3})
            );
            if allowed {
                assert!(d.plugin.error.is_none());
                assert!(
                    matches!(calls, [RunnerMessage::HostCall(sub), RunnerMessage::HostCall(reg)]
                    if sub.exchange_id == 3 && sub.command == json!({"Subscribe":["BeforeClose"]})
                        && reg.exchange_id == 4 && reg.command["CommandPalette"]["type"] == "register"
                        && reg.command["CommandPalette"]["id"] == "id"),
                    "{calls:?}"
                );
            } else {
                assert!(calls.is_empty());
                if palette {
                    assert!(matches!(d.plugin.error, Some(Error::GrantExhausted)));
                } else {
                    assert!(
                        matches!(d.plugin.error, Some(Error::Local(s)) if s.contains("unsupported palette delivery"))
                    );
                }
            }
        }
    }
}

#[test]
fn literal_configuration_and_raw_alias_replies_survive_both_transports() {
    struct Alias(Values);
    impl Plugin for Alias {
        fn load(&mut self, configuration: Values, h: &mut Host<'_>) {
            assert_eq!(configuration, self.0);
            let command = PluginCommand::GetPluginAliasConfiguration("alias".into());
            assert_eq!(
                h.command(command.clone()).unwrap(),
                TypedReply::StringMap(self.0.clone())
            );
            assert_eq!(h.call_raw(command).unwrap(), json!(self.0));
            assert_eq!(
                h.raw_json(json!({"GetPluginAliasConfiguration":"alias"}))
                    .unwrap(),
                json!(self.0)
            );
        }
    }
    for (key, value) in [
        ("greeting", "ordinary"),
        ("$serde_json::private::RawValue", "literal"),
        ("$serde_json::private::RawValue", r#"{"greeting":"wrong"}"#),
        ("$serde_json::private::RawValue", "42"),
    ] {
        let map = Values::from([(key.into(), value.into())]);
        for pipe in [
            Pipe::handshake(),
            Pipe::postcard_peer(1, true),
            Pipe::postcard_peer(2, true),
            Pipe::messages(None),
        ] {
            let mut d = loading(Alias(map.clone()), pipe, json!(map));
            for id in 3..=5 {
                d.wire.io.success(
                    id,
                    CommandType::GetPluginAliasConfiguration,
                    TypedReply::StringMap(map.clone()),
                );
            }
            assert!(d.step().unwrap());
            assert!(
                matches!(d.wire.io.sent.last(), Some(RunnerMessage::Finished(f)) if f.exchange_id == 6 && f.loaded && f.value.is_ok()),
                "{:?}",
                d.wire.io.sent
            );
        }
    }
}

#[test]
fn raw_reply_number_overflow_blocks_the_next_call_and_terminal() {
    #[derive(Default)]
    struct Catch {
        raw_json: bool,
        errors: Vec<Error>,
    }
    impl Plugin for Catch {
        fn load(&mut self, _: Values, h: &mut Host<'_>) {
            let result = if self.raw_json {
                h.raw_json(json!("GetPluginIds"))
            } else {
                h.call_raw(PluginCommand::GetPluginIds)
            };
            self.errors.push(result.unwrap_err());
            self.errors.push(h.get_plugin_ids().unwrap_err());
        }
    }
    for raw_json in [false, true] {
        let mut d = loading(
            Catch {
                raw_json,
                ..Default::default()
            },
            Pipe::handshake(),
            json!({}),
        );
        d.wire.io.after_flush.push_back(raw(
            br#"{"HostReply":{"exchange_id":3,"next_id":4,"reply":{"Ok":1e1000}}}"#,
        ));
        let Err(Error::Wire(error)) = d.step() else {
            panic!("expected terminal wire failure")
        };
        assert!(error.contains("number out of range"));
        assert!(
            matches!(d.plugin.errors.as_slice(), [Error::Wire(first),Error::Wire(second)] if *first == error && first == second)
        );
        assert!(d.step().is_err());
        assert!(matches!(&d.wire.io.sent[2..], [RunnerMessage::HostCall(c)] if c.exchange_id == 3));
        assert_eq!(d.wire.io.attempts, 3);
    }
}

#[test]
fn postcard_controls_bind_typed_and_raw_calls_to_the_grant() {
    struct Controls;
    impl Plugin for Controls {
        fn load(&mut self, _: Values, host: &mut Host<'_>) {
            assert_eq!(
                host.command(PluginCommand::Write(vec![0, 128, 255]))
                    .unwrap(),
                TypedReply::Unit(())
            );
            assert_eq!(
                host.call_raw(PluginCommand::GetSessionRun("work".into()))
                    .unwrap(),
                "run"
            );
            assert_eq!(
                host.raw_json(json!({"OpenTerminal":{"path":"/work"}}))
                    .unwrap(),
                Json::Null
            );
        }
    }
    for pipe in [
        Pipe::handshake(),
        Pipe::postcard_peer(2, true),
        Pipe::messages(None),
    ] {
        let mut driver = loading(Controls, pipe, json!({}));
        driver
            .wire
            .io
            .success(3, CommandType::Write, TypedReply::Unit(()));
        driver.wire.io.success(
            4,
            CommandType::GetSessionRun,
            TypedReply::String("run".into()),
        );
        driver.wire.io.success(
            5,
            CommandType::OpenTerminal,
            TypedReply::Launch(crate::protocol::LaunchReply::NullableTerminal(None)),
        );
        assert!(driver.step().unwrap());
        let [RunnerMessage::HostCall(write), RunnerMessage::HostCall(run), RunnerMessage::HostCall(open), RunnerMessage::Finished(end)] =
            &driver.wire.io.sent[2..]
        else {
            panic!("expected three controls")
        };
        assert_eq!(write.command, json!({"Write":{"$yinz-bytes":"AID/"}}));
        assert_eq!(
            (
                write.exchange_id,
                run.exchange_id,
                open.exchange_id,
                end.exchange_id
            ),
            (3, 4, 5, 6)
        );
        assert_eq!(write.actor, Some(Some(actor(1))));
        assert!(end.loaded && end.value.is_ok());
    }
}

#[test]
fn postcard_wrong_launch_success_retires_the_exchange() {
    struct Launch;
    impl Plugin for Launch {
        fn load(&mut self, _: Values, host: &mut Host<'_>) {
            for _ in 0..2 {
                assert!(matches!(
                    host.raw_json(json!({"OpenTerminal":{"path":"/work"}})),
                    Err(Error::Wire(_))
                ));
            }
        }
    }
    let mut driver = loading(Launch, Pipe::postcard_peer(2, true), json!({}));
    driver.wire.io.success(
        3,
        CommandType::OpenPluginPaneFloating,
        TypedReply::Launch(crate::protocol::LaunchReply::NullablePlugin(None)),
    );
    assert!(matches!(driver.step(), Err(Error::Wire(_))));
    assert!(
        matches!(&driver.wire.io.sent[2..], [RunnerMessage::HostCall(c)] if c.exchange_id == 3)
    );
}

#[test]
fn postcard_individual_palette_missing_return_paths_never_subscribes() {
    struct Provider;
    impl Plugin for Provider {
        const CAPABILITIES: Capabilities = Capabilities {
            palette: true,
            ..Capabilities::NONE
        };
        fn load(&mut self, _: Values, h: &mut Host<'_>) {
            assert!(matches!(
                palette::register(h, "id", "Title", Root::Static(vec![])),
                Err(Error::Local(_))
            ));
        }
    }
    // CommandPalette, its success and denial, and BeforeClose for the
    // prerequisite subscription. No first write is allowed in any case.
    for missing in [1002, 2002, 3002, 138] {
        let mut driver = loading(Provider, Pipe::messages(Some(missing)), json!({}));
        assert!(driver.step().unwrap());
        assert!(
            matches!(&driver.wire.io.sent[2..],[RunnerMessage::Finished(f)] if f.exchange_id==3 && f.loaded && f.value.is_ok())
        );
    }
}

#[test]
fn postcard_temporary_timer_requires_release_before_subscribing() {
    struct Timer {
        explicit: bool,
    }
    impl Plugin for Timer {
        const CAPABILITIES: Capabilities = Capabilities {
            render: true,
            ..Capabilities::NONE
        };
        fn load(&mut self, _: Values, h: &mut Host<'_>) {
            if self.explicit {
                h.command(PluginCommand::Subscribe(
                    [crate::types::data::EventType::Timer].into(),
                ))
                .unwrap();
            }
            let result = h.sleep(std::time::Duration::ZERO, |_| Ok(()));
            if self.explicit {
                result.unwrap();
            } else {
                assert!(matches!(result, Err(Error::Local(_))));
            }
        }
        fn render(&mut self, _: usize, _: usize, _: &mut Host<'_>) -> String {
            "now".into()
        }
    }
    for missing in [1008, 2008, 3008] {
        for explicit in [false, true] {
            let mut d = loading(Timer { explicit }, Pipe::messages(Some(missing)), json!({}));
            if explicit {
                d.wire
                    .io
                    .success(3, CommandType::Subscribe, TypedReply::Unit(()));
                d.wire
                    .io
                    .success(4, CommandType::SetTimeout, TypedReply::Unit(()));
            }
            assert!(d.step().unwrap());
            let end = if explicit { 5 } else { 3 };
            assert_eq!(d.wire.io.sent.len(), end);
            assert!(
                matches!(d.wire.io.sent.last(), Some(RunnerMessage::Finished(f)) if f.loaded && f.value.is_ok())
            );
            for (id, op) in [
                (
                    end + 1,
                    Operation::Update(Event {
                        event: json!({"Timer":0.0}),
                    }),
                ),
                (end + 2, Operation::Tick),
                (
                    end + 3,
                    Operation::Render(Render {
                        rows: 3,
                        columns: 4,
                    }),
                ),
            ] {
                let pipe = &mut d.wire.io;
                pipe.input = pipe
                    .codec
                    .encode_host(&HostMessage::Call(call(id as u64, op)))
                    .unwrap()
                    .into();
                assert!(d.step().unwrap());
                assert!(
                    matches!(d.wire.io.sent.last(), Some(RunnerMessage::Finished(f)) if f.value.is_ok())
                );
            }
            assert!(
                matches!(d.wire.io.sent.last(), Some(RunnerMessage::Finished(f)) if f.value == Ok(Value::Frame("now".into())))
            );
        }
    }
}

#[test]
fn postcard_worker_uses_only_its_own_callback_paths() {
    for (missing, job, kind) in [
        (314, "job", CommandType::PostMessageToPlugin),
        (114, "job", CommandType::PostMessageToPlugin),
        (319, "permission", CommandType::RequestPluginPermissions),
        (1008, "timer", CommandType::SetTimeout),
    ] {
        let mut pipe = Pipe::messages(Some(missing));
        let mut init = parent();
        init.role = Role::Worker(Worker {
            name: "jobs".into(),
        });
        pipe.after_flush[1] = pipe
            .codec
            .encode_host(&HostMessage::Initialize(init))
            .unwrap();
        let mut d = Driver::start(crate::worker_tests::Parent::default(), pipe).unwrap();
        let pipe = &mut d.wire.io;
        pipe.input = pipe
            .codec
            .encode_host(&HostMessage::Call(call(
                3,
                Operation::Message(Message {
                    name: job.into(),
                    payload: "ok".into(),
                }),
            )))
            .unwrap()
            .into();
        pipe.success(3, kind, TypedReply::Unit(()));
        assert!(d.step().unwrap());
        assert!(
            matches!(&d.wire.io.sent[2..],
                [RunnerMessage::HostCall(c), RunnerMessage::Finished(f)]
                if c.exchange_id == 3 && f.value.is_ok() && f.busy == Some(job != "job")
            ),
            "missing {missing}"
        );
    }
}

#[test]
fn postcard_private_permission_resumes_without_public_event() {
    struct Wait;
    impl Plugin for Wait {
        fn load(&mut self, _: Values, h: &mut Host<'_>) {
            h.wait_for_permissions(
                vec![crate::PermissionType::ReadApplicationState],
                |h, result| {
                    assert_eq!(result, Ok(PermissionStatus::Granted));
                    h.command(PluginCommand::CliPipeOutput(
                        "permission".into(),
                        "resumed".into(),
                    ))?;
                    Ok(())
                },
            )
            .unwrap();
        }
    }
    let mut d = loading(Wait, Pipe::messages(Some(119)), json!({}));
    d.wire.io.success(
        3,
        CommandType::RequestPluginPermissions,
        TypedReply::Unit(()),
    );
    assert!(d.step().unwrap());
    let pipe = &mut d.wire.io;
    let RunnerMessage::HostCall(request) = &pipe.sent[2] else {
        panic!("expected permission request")
    };
    let op = Operation::PermissionResult(Permission {
        id: request.permission_id.clone().unwrap(),
        outcome: Ok(PermissionStatus::Granted),
    });
    pipe.input = pipe
        .codec
        .encode_host(&HostMessage::Call(call(5, op)))
        .unwrap()
        .into();
    pipe.success(5, CommandType::CliPipeOutput, TypedReply::Unit(()));
    assert!(d.step().unwrap());
    assert!(
        matches!(&d.wire.io.sent[4..], [RunnerMessage::HostCall(c), RunnerMessage::Finished(f)]
        if c.command == json!({"CliPipeOutput":["permission","resumed"]}) && f.value.is_ok())
    );
}
