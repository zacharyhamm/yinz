//! Ordinary direct peers. The private channel orders observations only.
//! WorkerRuntime must learn the cause from its real stderr reader.
use super::*;
use crate::worker::{
    diagnostics::{publish, Publication},
    protocol::{
        tests::{assert_reserve, StreamFault},
        FrameIo,
    },
    server, MAX_ERRORS,
};
use native_fixture::{Control, Witness, GATED, NEXT, READ};
use native_scope::{now, remaining};
use std::{
    fs::File,
    sync::atomic::{AtomicBool, Ordering::SeqCst},
};
use yinz_plugin_protocol::frame::FrameCodec;
use yinz_test_support::Watched;

const TEN_SECONDS: u64 = 10_000_000_000;
const FIRST: &[u8] = b"ordinary\n\x1eYINZ-STEEL/1 CallbackRequest Other EncodeReserve TryReserveError bogus\x1f\n\x1eYINZ-STEEL/1 CallbackRequest Hos";
const LAST: &[u8] = b"last ordinary line\n";
const INCOMPLETE: &[u8] =
    b"\x1eYINZ-STEEL/1 CallbackRequest HostCall EncodeReserve TryReserveError incomplete\x1f";
const MARKER: &[u8] =
    b"\x1eYINZ-STEEL/1 CallbackRequest HostCall EncodeReserve TryReserveError first\x1f\n";
const BOTH: &[u8] = b"\x1eYINZ-STEEL/1 CallbackRequest HostCall EncodeReserve TryReserveError first\x1f\n\x1eYINZ-STEEL/1 CallbackRequest SourceRequest EncodeReserve TryReserveError second\x1f\nafter\n";
const PROVISIONAL: &str = "reserve Steel worker frame encoding buffer";
const PADDING: usize = MAX_ERRORS + 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) enum Case {
    Host,
    Resolver,
    Location,
    Source,
    LoopHost,
    LoopResolver,
    Pressure,
    Late,
    LateMarker,
    StatusFault,
    Expired,
    Eof,
    Incomplete,
    Oversized,
    EofMarker,
    FullMarker,
    EofFault,
    LiveFault,
    BeforeExpiry,
}

impl Case {
    fn kind(self) -> Option<&'static str> {
        match self {
            Self::Host | Self::LoopHost | Self::Pressure => Some("HostCall"),
            Self::Resolver | Self::Location | Self::LoopResolver => Some("ResolverRequest"),
            Self::Source => Some("SourceRequest"),
            _ => None,
        }
    }
    fn looping(self) -> bool {
        matches!(self, Self::LoopHost | Self::LoopResolver)
    }
    fn status(self) -> bool {
        matches!(
            self,
            Self::Late | Self::LateMarker | Self::StatusFault | Self::Expired
        )
    }
    fn padding(self) -> usize {
        if matches!(self, Self::Oversized | Self::FullMarker) {
            PADDING
        } else {
            0
        }
    }
    fn held(self) -> &'static [u8] {
        match self {
            Self::LateMarker => BOTH,
            Self::Incomplete => INCOMPLETE,
            Self::FullMarker | Self::EofMarker | Self::BeforeExpiry => MARKER,
            _ => LAST,
        }
    }
    fn record(self) -> Vec<u8> {
        format!(
            "\x1eYINZ-STEEL/1 CallbackRequest {} EncodeReserve TryReserveError {}\x1f\n",
            self.kind().unwrap(),
            capacity_overflow()
        )
        .into_bytes()
    }
    fn eval(self) -> Operation {
        let host = r#"(yinz-command "probe")"#;
        let resolver = r#"(yinz-plugin-resolve "./constant.scm")"#;
        let first = match self {
            Self::Resolver | Self::LoopResolver => resolver,
            Self::Location => "(yinz-plugin-location)",
            _ => host,
        };
        let source = if self.looping() {
            let second = if self == Self::LoopHost {
                resolver
            } else {
                host
            };
            format!(
                r#"
                (define (spin n)
                  (if (= n 1) (fixture-loop "entered") #f)
                  (spin (if (= n 0) 1 2)))
                (define first-caught
                  (with-handler (lambda (e) (if (equal? (error-object-message e) "{PROVISIONAL}") 'one #f))
                    (begin {first} #f)))
                (if (equal? first-caught 'one)
                  (let ((second-caught
                          (with-handler (lambda (e) (if (equal? (error-object-message e) "{PROVISIONAL}") 'two #f))
                            (begin {second} #f))))
                    (if (equal? second-caught 'two) (spin 0) (error "second escaped")))
                  (error "first escaped"))"#
            )
        } else if self == Self::Source {
            r#"(require "./constant.scm") (yinz-command "body must not run")"#.to_owned()
        } else {
            format!("(with-handler (lambda (e) (error-object-message e)) {first})")
        };
        Operation::Eval {
            source,
            path: None,
            origin: (self == Self::Source).then(|| "yinz-module:main.scm".into()),
        }
    }
}

fn cause(kind: &str, detail: &str, ordinary: &str) -> String {
    format!("Steel worker CallbackRequest {kind}: serialize Steel worker frame: reserve frame encoding buffer (EncodeReserve): TryReserveError: {detail}\nstderr: {ordinary}")
}

// Child side. The existing control reader enforces a later independent
// cutoff even when the evaluator or the blocking pipe writer is stuck.
struct Peer {
    case: Case,
    ack: Arc<File>,
    identity: Watched<Option<Witness>>,
    gate: Watched<u8>,
    until: u64,
}

const RETURNED: u64 = 10;
const IN_LOOP: u64 = 11;
const QUEUED: u64 = 12;

impl Peer {
    fn signal(&self, phase: u64, sequence: u64) {
        Witness {
            phase,
            sequence,
            ..self
                .identity
                .wait_until("challenge", remaining(self.until), |id| *id)
        }
        .send(&self.ack, self.until);
    }
    fn wait(&self, step: u8) {
        self.gate
            .wait_until("parent gate", remaining(self.until), |n| {
                (*n == step).then_some(())
            });
    }
    fn park(&self) -> ! {
        self.wait(u8::MAX);
        unreachable!()
    }
}

pub(super) fn peer(
    case: Case,
    mut wire: File,
    ack: Arc<File>,
    identity: Watched<Option<Witness>>,
    gate: Watched<u8>,
    until: u64,
) -> ! {
    let peer = Arc::new(Peer {
        case,
        ack,
        identity,
        gate,
        until,
    });
    if case.kind().is_some() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let error = server::run_fixture(CallbackIo {
            peer: peer.clone(),
            // Keep the original writer open through RETURNED and park so
            // dropping CallbackIo cannot race the live stderr drain with EOF.
            wire: wire.try_clone().unwrap(),
            events: events.clone(),
            flags: Mutex::new(None),
        })
        .unwrap_err();
        assert!(!case.looping());
        assert_reserve(&error, Phase::CallbackRequest);
        assert_eq!(
            *events.lock().unwrap(),
            [
                Event::Enter,
                Event::Fault,
                Event::Publish,
                Event::Catchable,
                Event::Return
            ]
        );
        peer.signal(RETURNED, if case == Case::Pressure { 3 } else { 2 });
        peer.park();
    }
    STEEL_CODEC
        .write_json(&mut wire, &Response::Finished(Ok(Output::Ready)))
        .unwrap();
    peer.signal(GATED, 1);
    let mut stderr = io::stderr().lock();
    if case == Case::LiveFault {
        peer.park();
    }
    if case == Case::BeforeExpiry {
        peer.wait(READ);
        stderr.write_all(MARKER).unwrap();
        peer.signal(QUEUED, 2);
        peer.park();
    }
    assert!(matches!(
        STEEL_CODEC.read_json(&mut io::stdin().lock()).unwrap(),
        Request::Call(Operation::Output)
    ));
    if case.status() {
        stderr.write_all(FIRST).unwrap();
        STEEL_CODEC
            .write_json(
                &mut wire,
                &Response::Finished(Ok(Output::Text("healthy".into()))),
            )
            .unwrap();
        peer.wait(READ);
        stderr.write_all(case.held()).unwrap();
        unsafe { libc::_exit(23) }
    }
    stderr.write_all(&vec![b'p'; case.padding()]).unwrap();
    peer.wait(READ);
    drop(wire);
    peer.wait(NEXT);
    stderr.write_all(case.held()).unwrap();
    peer.signal(QUEUED, 2);
    peer.park();
}

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Enter,
    Fault,
    Publish,
    Catchable,
    Retry,
    Suppressed,
    Return,
}

struct CallbackIo {
    peer: Arc<Peer>,
    wire: File,
    events: Arc<Mutex<Vec<Event>>>,
    flags: Mutex<Option<i32>>,
}

fn flags() -> i32 {
    let flags = unsafe { libc::fcntl(2, libc::F_GETFL) };
    assert!(flags >= 0);
    flags
}

fn fill() -> (i32, usize) {
    let saved = flags();
    assert_eq!(saved & libc::O_NONBLOCK, 0);
    assert_eq!(
        unsafe { libc::fcntl(2, libc::F_SETFL, saved | libc::O_NONBLOCK) },
        0
    );
    let filler = [b'f'; 4096];
    let mut total = 0;
    for n in [4096, 1] {
        loop {
            assert!(total < 16 * 1024 * 1024);
            let written = unsafe { libc::write(2, filler.as_ptr().cast(), n) };
            if written < 0 {
                assert_eq!(io::Error::last_os_error().kind(), io::ErrorKind::WouldBlock);
                break;
            }
            assert!(written > 0);
            total += written as usize;
        }
    }
    assert!(total > 0);
    assert_eq!(unsafe { libc::fcntl(2, libc::F_SETFL, saved) }, 0);
    assert_eq!(flags(), saved);
    (saved, total)
}

impl FrameIo for CallbackIo {
    fn input(&self) -> impl Read + '_ {
        io::stdin().lock()
    }
    fn output(&self) -> impl Write + '_ {
        &self.wire
    }

    fn setup(&self, runtime: &mut crate::Runtime) {
        if !self.peer.case.looping() {
            return;
        }
        let peer = self.peer.clone();
        let events = self.events.clone();
        let first = AtomicBool::new(true);
        runtime.register_json_function("fixture-loop", move |value| {
            if first.swap(false, SeqCst) {
                assert_eq!(value, "entered");
                assert_eq!(
                    *events.lock().unwrap(),
                    [
                        Event::Enter,
                        Event::Fault,
                        Event::Publish,
                        Event::Catchable,
                        Event::Retry,
                        Event::Suppressed
                    ]
                );
                peer.signal(IN_LOOP, 2);
            }
            Ok(Value::Null)
        });
    }

    fn codec(&self, phase: Phase) -> FrameCodec {
        match phase {
            Phase::Call => {
                self.peer.signal(GATED, 1);
                if self.peer.case == Case::Pressure {
                    self.peer.wait(READ);
                }
            },
            Phase::Ready | Phase::CallbackRequest => {},
            _ => panic!("unexpected {phase:?}"),
        }
        STEEL_CODEC
    }

    fn entering(&self, request: &Response) {
        let mut events = self.events.lock().unwrap();
        let case = self.peer.case;
        if events.is_empty() {
            assert!(match request {
                Response::HostCall(value) => case.kind() == Some("HostCall") && value == "probe",
                Response::ResolverRequest(None) => case == Case::Location,
                Response::ResolverRequest(Some(path)) =>
                    matches!(case, Case::Resolver | Case::LoopResolver) && path == "./constant.scm",
                Response::SourceRequest { origin, specifier } =>
                    case == Case::Source
                        && origin == "yinz-module:main.scm"
                        && specifier == "./constant.scm",
                _ => false,
            });
            events.push(Event::Enter);
        } else {
            assert_eq!(
                *events,
                [Event::Enter, Event::Fault, Event::Publish, Event::Catchable]
            );
            assert!(matches!(
                (case, request),
                (Case::LoopHost, Response::ResolverRequest(Some(_)))
                    | (Case::LoopResolver, Response::HostCall(_))
            ));
            events.push(Event::Retry);
        }
    }

    fn reserve(
        &self,
        phase: Phase,
        bytes: &mut Vec<u8>,
        size: usize,
    ) -> Result<(), TryReserveError> {
        if phase != Phase::CallbackRequest {
            return bytes.try_reserve_exact(size);
        }
        assert_eq!(*self.events.lock().unwrap(), [Event::Enter]);
        if self.peer.case == Case::Pressure {
            let (saved, total) = fill();
            *self.flags.lock().unwrap() = Some(saved);
            self.peer.signal(total as u64, 2);
            self.peer.wait(NEXT);
        }
        self.events.lock().unwrap().push(Event::Fault);
        Err(capacity_overflow())
    }

    fn publish(&self, record: &[u8]) -> bool {
        assert_eq!(record, self.peer.case.record());
        let saved = *self.flags.lock().unwrap();
        let mut trace = Publication::default();
        if let Some(initial) = saved {
            assert_eq!(flags(), initial);
            assert_eq!(initial & libc::O_NONBLOCK, 0);
        }
        let sent = publish(record, &mut trace);
        let after = flags();
        if let Some(initial) = saved {
            assert_eq!(after, initial);
            assert!(!sent);
            assert!((1..=4).contains(&trace.attempts) && trace.blocked > 0);
            assert!((0..=100).contains(&trace.poll_ms));
        } else {
            assert!(sent);
        }
        self.events.lock().unwrap().push(Event::Publish);
        if self.peer.case.looping() {
            self.peer.wait(READ);
        }
        sent
    }

    fn provisional(&self, pending: bool) {
        self.events.lock().unwrap().push(if pending {
            Event::Suppressed
        } else {
            Event::Catchable
        });
    }

    fn executed(&self, result: &Result<Output>) {
        assert!(!self.peer.case.looping());
        match result {
            Err(e) if self.peer.case == Case::Source => assert_eq!(
                format!("{e:#}"),
                format!("resolve \"./constant.scm\" from yinz-module:main.scm: {PROVISIONAL}")
            ),
            Ok(Output::Eval(eval)) if self.peer.case != Case::Source => {
                assert_eq!(eval.values, [format!("\"{PROVISIONAL}\"")])
            },
            _ => panic!("unexpected execution outcome"),
        }
        self.events.lock().unwrap().push(Event::Return);
    }
}

// Parent side. Pass every successful read through unchanged, including
// partial records. Only the explicitly selected fault sites replace a read.
pub(in crate::worker::client) struct Observation {
    case: Case,
    control: Control,
    ack: File,
    identity: Witness,
    guard: Arc<Guard>,
    until: u64,
    armed: bool,
    released: bool,
    eof: bool,
    fault: bool,
    live: Vec<u8>,
    final_bytes: Vec<u8>,
}

fn available(pipe: &ChildStderr) -> usize {
    let mut n = 0i32;
    assert_eq!(
        unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD, &mut n) },
        0
    );
    n.try_into().unwrap()
}

impl Observation {
    fn live(&self) {
        assert!(native_wait::live(self.identity.group));
    }
    fn send(&self, byte: u8) {
        self.control.send(byte, self.until);
    }
    fn expect(&self, phase: u64, sequence: u64) {
        assert_eq!(
            Witness::receive(&self.ack, self.until),
            Witness {
                phase,
                sequence,
                ..self.identity
            }
        );
        self.live();
    }

    pub(in crate::worker::client) fn stdout(
        &mut self,
        read: &io::Result<usize>,
        errors: &ChildStderr,
        ordinary: &[u8],
    ) {
        if let Ok(n) = read {
            if self.case.kind().is_some() || self.armed {
                panic!("unexpected stdout read {n}");
            }
            if *n == 0 {
                assert!(self.released && !self.eof);
                self.live();
                assert_eq!(ordinary, &self.live[..self.live.len().min(MAX_ERRORS)]);
                assert_eq!(available(errors), 0);
                self.eof = true;
                self.send(NEXT);
                self.expect(QUEUED, 2);
                assert_eq!(available(errors), self.case.held().len());
            }
        }
    }

    pub(in crate::worker::client) fn read(
        &mut self,
        site: Drain,
        output: &mut ChildStdout,
        errors: &mut ChildStderr,
        buf: &mut [u8],
        ordinary: &[u8],
    ) -> io::Result<usize> {
        match site {
            Drain::Live => assert!(!self.eof),
            Drain::Status => {
                assert!(self.released && self.armed);
                self.guard.verify(Cause::Status, Some(23));
            },
            Drain::Eof => assert!(self.eof),
        }
        if matches!(
            (site, self.case),
            (Drain::Live, Case::LiveFault)
                | (Drain::Status, Case::StatusFault)
                | (Drain::Eof, Case::EofFault)
        ) {
            assert!(!self.fault);
            self.fault = true;
            return Err(StreamFault::Body.error());
        }
        let result = errors.read(buf);
        match &result {
            Ok(n) if *n > 0 => {
                let bytes = &buf[..*n];
                if site != Drain::Live {
                    self.final_bytes.extend_from_slice(bytes);
                    assert!(self.case.held().starts_with(&self.final_bytes));
                } else {
                    assert!(self.live.len() + n <= PADDING);
                    self.live.extend_from_slice(bytes);
                    if self.case.kind().is_some() {
                        let expected = self.case.record();
                        assert!(
                            expected.starts_with(&self.live),
                            "unexpected stderr: {}",
                            String::from_utf8_lossy(&self.live)
                        );
                        if self.live == expected {
                            if self.case.looping() {
                                self.send(READ);
                                self.expect(IN_LOOP, 2);
                            } else {
                                self.expect(RETURNED, 2);
                                // The live drain must see a silent, still-open stdout
                                // even if the peer finished before our next read.
                                assert_eq!(
                                    output.read_exact(&mut [0]).unwrap_err().kind(),
                                    io::ErrorKind::WouldBlock
                                );
                            }
                            self.released = true;
                        }
                    }
                }
            },
            Err(e)
                if site == Drain::Live
                    && e.kind() == io::ErrorKind::WouldBlock
                    && !self.released =>
            {
                if self.armed {
                    assert_eq!(ordinary, FIRST);
                    assert_eq!(self.live, FIRST);
                    assert_eq!(available(errors), 0);
                    self.live();
                    self.send(READ);
                    native_wait::terminal(self.identity.group, 23, self.until);
                    assert_eq!(available(errors), self.case.held().len());
                    self.released = true;
                } else if !self.case.status()
                    && self.case.kind().is_none()
                    && self.case != Case::BeforeExpiry
                    && self.live.len() == self.case.padding()
                {
                    assert!(self.live.iter().all(|b| *b == b'p'));
                    assert_eq!(ordinary, &self.live[..self.live.len().min(MAX_ERRORS)]);
                    assert_eq!(available(errors), 0);
                    self.live();
                    self.send(READ);
                    self.released = true;
                }
            },
            _ => {},
        }
        result
    }
}

fn start(case: Case) -> WorkerRuntime {
    let pin = native_fixture::Pin::open();
    let (control, launch) =
        native_fixture::channels(pin.image, now() + 3 * TEN_SECONDS, false, None).unwrap();
    let (mut runtime, ack, identity) = launch.start_with(Some(case));
    let until = now() + TEN_SECONDS;
    control.challenge(until);
    let actual = Witness::receive(&ack, until);
    let guard = runtime.process.1.clone().unwrap();
    assert!(runtime
        .process
        .0
        .inspect(|child| guard.enroll(child, actual == identity && pin.current())));
    assert!(runtime.transport.pending().is_empty() && runtime.diagnostics.ordinary().is_empty());
    runtime.host = Box::new(|_| panic!("unexpected host dispatch"));
    runtime.probe = Some(Probe {
        diagnostic: Some(Observation {
            case,
            control,
            ack,
            identity,
            guard,
            until: now() + TEN_SECONDS,
            armed: false,
            released: false,
            eof: false,
            fault: false,
            live: Vec::new(),
            final_bytes: Vec::new(),
        }),
        ..Default::default()
    });
    runtime
}

fn observation(runtime: &WorkerRuntime) -> &Observation {
    runtime.probe.as_ref().unwrap().diagnostic.as_ref().unwrap()
}

fn verify(runtime: &mut WorkerRuntime, cause: Cause, code: Option<i32>) {
    let observed = observation(runtime);
    observed.guard.verify(cause, code);
    reaped(observed.identity.pid);
    assert!(runtime.transport.pending().is_empty());
    assert_eq!(runtime.transport.pipes().1.read(&mut [0; 1]).unwrap(), 0);
    native_fixture::await_eof(&observation(runtime).ack, now() + TEN_SECONDS);
}

fn callback(case: Case) {
    let mut runtime = start(case);
    let started = Instant::now();
    let error = runtime.call(case.eval()).err().unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    let expected = cause(case.kind().unwrap(), &capacity_overflow().to_string(), "");
    assert_eq!(error.to_string(), expected);
    let observed = observation(&runtime);
    assert!(observed.released);
    assert_eq!(observed.live, case.record());
    let probe = runtime.probe.as_ref().unwrap();
    assert_eq!(probe.stages.len(), 1);
    assert_eq!(probe.body_appends, 0);
    verify(&mut runtime, Cause::Terminate, None);
    assert_eq!(runtime.transport.pipes().2.read(&mut [0; 1]).unwrap(), 0);
    for result in [runtime.take_output(), runtime.take_logs()] {
        assert_eq!(result.unwrap_err().to_string(), expected);
    }
}

#[test]
fn returning_callback_reserve() {
    for case in [Case::Host, Case::Resolver, Case::Location, Case::Source] {
        callback(case);
    }
}

#[test]
fn caught_host_never_returns() {
    callback(Case::LoopHost);
}

#[test]
fn caught_resolver_never_returns() {
    callback(Case::LoopResolver);
}

#[test]
fn publication_pressure_preserves_cause() {
    let mut runtime = start(Case::Pressure);
    let frame = runtime
        .stage(&Request::Call(Case::Pressure.eval()))
        .unwrap();
    runtime
        .send_frame(&frame, Instant::now() + DEADLINE)
        .unwrap();
    let observed = observation(&runtime);
    observed.send(READ);
    let filled = Witness::receive(&observed.ack, observed.until);
    let total = available(runtime.transport.pipes().2);
    let observed = observation(&runtime);
    assert!(total > 0 && total < 16 * 1024 * 1024);
    assert_eq!(
        filled,
        Witness {
            phase: total as u64,
            sequence: 2,
            ..observed.identity
        }
    );
    observed.live();
    observed.send(NEXT);
    observed.expect(RETURNED, 3);
    assert_eq!(available(runtime.transport.pipes().2), total);
    runtime.process.terminate();
    verify(&mut runtime, Cause::Terminate, None);
    let mut actual = Vec::new();
    runtime
        .transport
        .pipes()
        .2
        .read_to_end(&mut actual)
        .unwrap();
    assert_eq!(actual, vec![b'f'; total]);
}

fn late(case: Case) {
    let mut runtime = start(case);
    let pid = runtime.process_id();
    assert_eq!(runtime.take_output().unwrap(), "healthy");
    assert_eq!(runtime.process_id(), pid);
    observation(&runtime).live();
    assert_eq!(runtime.diagnostics.ordinary(), FIRST);
    let probe = runtime.probe.as_mut().unwrap();
    let before = probe.io;
    probe.diagnostic.as_mut().unwrap().armed = true;
    let expired = case == Case::Expired;
    let error = if expired {
        runtime
            .call_before(Operation::Output, Instant::now())
            .err()
            .unwrap()
    } else {
        runtime.take_output().unwrap_err()
    };
    let observed = observation(&runtime);
    assert!(observed.released && !observed.eof);
    let after = runtime.probe.as_ref().unwrap().io;
    assert_eq!(after.writes, before.writes);
    assert_eq!(after.stdout_reads, before.stdout_reads);
    let ordinary = std::str::from_utf8(FIRST).unwrap();
    let expected = match case {
        Case::LateMarker => format!(
            "{}\nSteel worker exited with exit status: 23",
            cause("HostCall", "first", &format!("{ordinary}after\n"))
        ),
        Case::Late => {
            format!("Steel worker exited with exit status: 23: {ordinary}last ordinary line\n")
        },
        Case::StatusFault => format!("Steel worker exited with exit status: 23: {ordinary}"),
        Case::Expired => "Steel worker exceeded 30 second deadline".to_owned(),
        _ => unreachable!(),
    };
    assert_eq!(error.to_string(), expected);
    assert_eq!(observed.fault, case == Case::StatusFault);
    if expired || observed.fault {
        assert!(observed.final_bytes.is_empty());
        assert_eq!(available(runtime.transport.pipes().2), case.held().len());
    } else {
        assert_eq!(observed.final_bytes, case.held());
        assert_eq!(available(runtime.transport.pipes().2), 0);
    }
    verify(
        &mut runtime,
        if expired {
            Cause::Deadline
        } else {
            Cause::Status
        },
        Some(23),
    );
}

#[test]
fn late_ordinary_after_empty_drain() {
    late(Case::Late);
}

#[test]
fn late_terminal_after_empty_drain() {
    late(Case::LateMarker);
}

fn eof(case: Case) {
    let mut runtime = start(case);
    let error = runtime.take_output().unwrap_err();
    let observed = observation(&runtime);
    assert!(observed.eof);
    assert_eq!(observed.live.len(), case.padding());
    if case == Case::EofFault {
        assert!(observed.fault);
        StreamFault::Body.assert_cause(&error, "read Steel worker diagnostics");
        assert_eq!(available(runtime.transport.pipes().2), LAST.len());
    } else {
        assert_eq!(observed.final_bytes, case.held());
        assert_eq!(available(runtime.transport.pipes().2), 0);
        let prefix = "p".repeat(case.padding().min(MAX_ERRORS));
        let expected = match case {
            Case::EofMarker | Case::FullMarker => format!(
                "{}\nSteel worker stdout EOF",
                cause("HostCall", "first", &prefix)
            ),
            Case::Oversized => format!("Steel worker exited: {prefix}"),
            _ => format!(
                "Steel worker exited: {}",
                std::str::from_utf8(case.held()).unwrap()
            ),
        };
        assert_eq!(error.to_string(), expected);
    }
    verify(&mut runtime, Cause::Terminate, None);
}

#[test]
fn stdout_eof_with_live_peer() {
    for case in [Case::Eof, Case::Incomplete, Case::EofMarker] {
        eof(case);
    }
}

#[test]
fn terminal_after_full_retention() {
    eof(Case::Oversized);
    eof(Case::FullMarker);
}

#[test]
fn diagnostic_failure_and_deadline_order() {
    late(Case::StatusFault);
    late(Case::Expired);
    eof(Case::EofFault);
    let mut runtime = start(Case::LiveFault);
    let error = runtime.take_output().unwrap_err();
    StreamFault::Body.assert_cause(&error, "read Steel worker diagnostics");
    verify(&mut runtime, Cause::Terminate, None);

    let mut runtime = start(Case::BeforeExpiry);
    let observed = observation(&runtime);
    observed.send(READ);
    observed.expect(QUEUED, 2);
    assert_eq!(available(runtime.transport.pipes().2), MARKER.len());
    let error = runtime
        .call_before(Operation::Output, Instant::now())
        .err()
        .unwrap();
    assert_eq!(error.to_string(), cause("HostCall", "first", ""));
    verify(&mut runtime, Cause::Terminate, None);
}
