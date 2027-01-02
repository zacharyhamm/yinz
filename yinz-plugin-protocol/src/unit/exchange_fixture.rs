//! Per-exchange synchronous admissions. No background waiter or other reader
//! of the runner pipes. The control/acknowledgement pipes are independent.
use super::*;
use crate::supervisor::{fixture::*, *};
use std::cell::{Cell, RefCell};
use std::io::{PipeReader, PipeWriter};
use std::os::fd::OwnedFd;
use std::os::unix::{
    net::UnixDatagram,
    process::{CommandExt, ExitStatusExt},
};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use yinz_sys::child::{ChildSetup, SharedFd, Step};

pub type Outcome = Result<usize, i32>;
pub fn outcome(result: &io::Result<usize>) -> Outcome {
    result
        .as_ref()
        .copied()
        .map_err(|error| error.raw_os_error().unwrap_or(-1))
}

#[derive(Debug, Clone, Copy)]
pub enum Event<'a> {
    Time(Instant, Instant, bool),
    Token(&'a Interrupt, bool),
    Batch,
    Write(usize, &'a [u8]),
    Written(usize, Outcome),
    Read(usize),
    ReadResult(Outcome),
    Decode,
    Reserve(usize),
    Committed(usize),
    Diagnostic(bool, usize),
    DiagnosticResult(bool, Outcome),
    Poll(&'a [PipeStream], &'a [libc::pollfd], i32, Instant),
    Polled(&'a [PipeStream], &'a [libc::pollfd], Outcome),
    Status,
    Observed(&'a io::Result<ProcessStatus>),
    Closure,
    Retire(&'a ExchangeError, Option<&'a ExchangeError>),
    Retry,
}

#[derive(Debug, Copy, Clone)]
pub enum Action {
    Pass,
    Limit(usize),
    Error(i32),
    Overflow,
    WriteZero,
    Expire(Instant),
    Invalid(PipeStream),
}

impl Action {
    pub fn limit(self, n: usize) -> io::Result<usize> {
        assert!(n > 0);
        match self {
            Self::Pass => Ok(n),
            Self::Limit(limit) => {
                assert!((1..=n).contains(&limit));
                Ok(limit)
            },
            Self::Error(errno) => Err(io::Error::from_raw_os_error(errno)),
            _ => panic!("invalid I/O action {self:?}"),
        }
    }

    pub fn poll(
        self,
        fds: &mut [libc::pollfd],
        streams: &[PipeStream],
    ) -> Option<io::Result<usize>> {
        match self {
            Self::Pass => None,
            Self::Invalid(stream) => {
                fds[streams.iter().position(|s| *s == stream).unwrap()].revents = libc::POLLNVAL;
                Some(Ok(1))
            },
            Self::Error(errno) => Some(Err(io::Error::from_raw_os_error(errno))),
            _ => panic!("invalid poll action"),
        }
    }
}

type Callback = dyn FnMut(&FrameExchange, Event<'_>) -> Action;
pub struct Hook {
    callback: RefCell<Box<Callback>>,
    pub final_chunk: Cell<usize>,
    pub clock: Cell<Option<Instant>>,
    pub control: Cell<Option<(Instant, Option<ExchangeError>)>>,
}
impl Default for Hook {
    fn default() -> Self {
        Self {
            callback: RefCell::new(Box::new(|_, _| Action::Pass)),
            final_chunk: Cell::new(CHUNK),
            clock: Cell::default(),
            control: Cell::default(),
        }
    }
}
impl FrameExchange {
    pub(super) fn event(&self, event: Event<'_>) -> Action {
        (self.hook.callback.borrow_mut())(self, event)
    }
}

// Direct, isolated interpreter with a fixed vocabulary. Report actual counts
// separately from runner data, including when a nonblocking writer fills.
const WORKER: &str = r#"
import os, socket, array, signal, select, time
def channel(name):
    return int(os.path.basename(os.environ['YINZ_TEST_RUNNER_'+name+'_PATH']))
control=os.fdopen(channel('CONTROL'),'rb',buffering=0)
ack=channel('READY')
sock=socket.socket(fileno=int(os.environ['EXCHANGE_SOCKET']))
def report(n):
    data=(str(n)+'\n').encode()
    assert os.write(ack,data)==len(data)
def pattern(i):
    return (i*29+i//256+i//4096*7)%256
def noise(start,size):
    return bytes(pattern(i) for i in range(start,start+size))
def write(fd,data):
    n=os.write(fd,data)
    assert n==len(data)
    return n
def read(n):
    data=bytearray()
    while len(data)<n:
        piece=os.read(0,min(n-len(data),16384))
        assert piece
        data.extend(piece)
    return bytes(data)
report(os.getpid())
for line in control:
    op,*args=line.decode().split()
    if op=='exit': os._exit(37)
    if op=='signal': os.kill(os.getpid(),signal.SIGTERM)
    if op=='close': os.close(int(args[0])); report(0)
    elif op=='eof':
        assert os.read(0,1)==b''
        write(2,b'late')
        os._exit(37)
    elif op=='hold':
        sock.sendmsg([b'w'],[(socket.SOL_SOCKET,socket.SCM_RIGHTS,array.array('i',[int(args[0])]))])
        report(1)
    elif op=='out': report(write(int(args[0]),bytes.fromhex(args[1])))
    elif op=='check':
        expected=bytes.fromhex(args[0])
        assert read(len(expected))==expected
        report(len(expected))
    elif op=='bulk':
        n=int(args[0])
        assert read(4)==n.to_bytes(4,'big') and read(n)==b'x'*n
        report(n+4)
    elif op=='fill':
        pos,limit=map(int,args)
        os.set_blocking(2,False)
        while pos<limit:
            try: pos+=os.write(2,noise(pos,min(4096,limit-pos)))
            except BlockingIOError:
                try: pos+=os.write(2,noise(pos,1))
                except BlockingIOError: break
        report(pos)
    elif op=='pattern':
        pos,size=map(int,args)
        report(write(2,noise(pos,size)))
    elif op=='finish':
        pos,limit=map(int,args)
        deadline=time.monotonic()+8
        while pos<limit:
            assert time.monotonic()<deadline
            try: pos+=os.write(2,noise(pos,min(4096,limit-pos)))
            except BlockingIOError: select.select([],[2],[],0.1)
        report(pos)
    else: raise AssertionError(op)
os._exit(93)
"#;

pub fn pattern(n: usize) -> Vec<u8> {
    (0..n)
        .map(|i| (i * 29 + i / 256 + i / 4096 * 7) as u8)
        .collect()
}

pub fn wire(payload: &[u8]) -> Vec<u8> {
    [&(payload.len() as u32).to_be_bytes()[..], payload].concat()
}

pub fn future() -> Instant {
    Instant::now() + Duration::from_secs(20)
}
pub fn soon() -> Instant {
    Instant::now() + Duration::from_millis(250)
}
pub fn expire(deadline: Instant) {
    assert!(deadline > Instant::now() && deadline < Instant::now() + Duration::from_secs(3));
    while Instant::now() < deadline {
        std::thread::yield_now();
    }
}

pub fn mask(pipe: &impl AsFd) -> i16 {
    // Inspect readiness without reading the runner's bytes.
    let mut ready = [PollFd::new(pipe.as_fd(), PollFlags::POLLIN)];
    nix::poll::poll(&mut ready, PollTimeout::ZERO).unwrap();
    ready[0].revents().unwrap().bits()
}

pub fn readable(peer: &FrameExchange) {
    assert_ne!(mask(peer.output.as_ref().unwrap()) & libc::POLLIN, 0);
}

pub fn natural() -> Config {
    Config::terminal(NativeExit::Exited(EXIT))
}

pub struct Worker {
    pub pid: i32,
    control: RefCell<PipeWriter>,
    ack: RefCell<PipeReader>,
    socket: UnixDatagram,
    bound: Instant,
    // Close our control copy before fixture fallback waits for EOF.
    pub guard: Fixture,
}

pub fn spawn(
    config: Config,
    cap: usize,
    seconds: u32,
) -> (Rc<Worker>, Result<FrameExchange, SetupError>) {
    spawn_with(config, cap, seconds, FrameExchange::spawn)
}

/// Replaces the alarm set by Gates, which has already reset and unblocked SIGALRM.
#[expect(
    unsafe_code,
    reason = "yinz-sys has no step that checks an alarm before it starts a group"
)]
fn bound(command: &mut Command, seconds: u32, gated_group: bool) {
    use nix::unistd::{alarm, getpgrp, setpgid, Pid};
    let parent_group = getpgrp();
    // SAFETY: the closure only makes async-signal-safe system calls. It neither allocates nor
    // locks, and its errors are plain errno values.
    unsafe {
        command.pre_exec(move || {
            let remaining = match seconds {
                0 => alarm::cancel(),
                seconds => alarm::set(seconds),
            };
            if gated_group {
                if remaining.is_none() || seconds == 0 || getpgrp() != parent_group {
                    return Err(io::Error::from_raw_os_error(libc::EINVAL));
                }
                setpgid(Pid::from_raw(0), Pid::from_raw(0))?;
            }
            Ok(())
        });
    }
}

fn spawn_with(
    config: Config,
    cap: usize,
    seconds: u32,
    constructor: fn(Command, FrameCodec) -> Result<FrameExchange, SetupError>,
) -> (Rc<Worker>, Result<FrameExchange, SetupError>) {
    let (socket, child) = UnixDatagram::pair().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let child: SharedFd = Arc::new(child.into());
    let mut command = Command::new("python3");
    command
        .args(["-I", "-S", "-c", WORKER])
        .env("EXCHANGE_SOCKET", child.as_raw_fd().to_string());
    let gated_group = config.gated_group;
    let guard = Fixture::arm(
        &mut command,
        Instant::now() + Duration::from_secs(8),
        config,
    );
    bound(&mut command, seconds, gated_group);
    // Only the child inherits the socket.
    command.child_setup([Step::Inherit(child)]);
    let registration = register(&guard.context);
    let peer = constructor(command, FrameCodec::new(cap));
    drop(registration);
    if let Err(SetupError::Spawn(error)) = &peer {
        panic!("spawn exchange fixture: {error}");
    }
    let (control, ack) = guard.gates();
    let worker = Rc::new(Worker {
        pid: guard.pid(),
        guard,
        control: RefCell::new(control),
        ack: RefCell::new(ack),
        socket,
        bound: Instant::now() + Duration::from_secs(15),
    });
    (worker, peer)
}

impl Worker {
    pub fn request(&self, cmd: &str) {
        assert!(Instant::now() < self.bound);
        writeln!(self.control.borrow_mut(), "{cmd}").unwrap();
    }
    pub fn count(&self) -> usize {
        let mut n = 0;
        let deadline = self.bound.min(Instant::now() + Duration::from_secs(5));
        for _ in 0..12 {
            let mut byte = [0];
            read_exact_until(&mut *self.ack.borrow_mut(), &mut byte, deadline).unwrap();
            if byte[0] == b'\n' {
                return n;
            }
            assert!(byte[0].is_ascii_digit());
            n = n * 10 + (byte[0] - b'0') as usize;
        }
        panic!("invalid fixture count")
    }
    pub fn ask(&self, cmd: &str) -> usize {
        self.request(cmd);
        self.count()
    }
    pub fn close(&self, fd: i32) {
        assert_eq!(self.ask(&format!("close {fd}")), 0);
    }
    pub fn bytes(&self, op: &str, bytes: &[u8]) {
        use std::fmt::Write;
        let mut cmd = format!("{op} ");
        for b in bytes {
            write!(&mut cmd, "{b:02x}").unwrap();
        }
        assert_eq!(self.ask(&cmd), bytes.len());
    }
    pub fn out(&self, b: &[u8]) {
        self.bytes("out 1", b);
    }
    pub fn err(&self, b: &[u8]) {
        self.bytes("out 2", b);
    }
    pub fn check(&self, b: &[u8]) {
        self.bytes("check", b);
    }
    pub fn running(&self) {
        assert_running(self.pid);
    }
    pub fn witness(&self, exit: NativeExit) {
        assert_eq!(
            await_terminal(
                self.pid,
                self.bound.min(Instant::now() + Duration::from_secs(5))
            )
            .unwrap(),
            exit
        );
    }
    pub fn exit(&self) {
        self.request("exit");
        self.witness(NativeExit::Exited(EXIT));
    }
    pub fn hold(&self, fd: i32) -> OwnedFd {
        assert_eq!(self.ask(&format!("hold {fd}")), 1);
        // A single descriptor from this fixture, over a private socketpair.
        use rustix::net::{
            recvmsg, RecvAncillaryBuffer, RecvAncillaryMessage::ScmRights, RecvFlags,
        };
        let mut tag = [0];
        let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let received = recvmsg(
            &self.socket,
            &mut [io::IoSliceMut::new(&mut tag)],
            &mut control,
            RecvFlags::empty(),
        )
        .unwrap();
        assert_eq!(received.bytes, 1);
        let mut messages = control.drain();
        let Some(ScmRights(mut writers)) = messages.next() else {
            panic!("expected a descriptor");
        };
        let writer = writers.next().unwrap();
        assert!(writers.next().is_none());
        rustix::io::fcntl_setfd(&writer, rustix::io::FdFlags::CLOEXEC).unwrap();
        writer
    }
}

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Trace {
    pub deadlines: Vec<Instant>,
    pub tokens: Vec<(usize, bool)>,
    pub reads: Vec<(usize, usize, usize)>,
    pub results: Vec<Outcome>,
    pub decodes: usize,
    pub reserves: Vec<usize>,
    pub writes: Vec<(usize, usize)>,
    pub written: Vec<Outcome>,
    write_offset: usize,
    pub diagnostics: Vec<(bool, usize, Outcome)>,
    pub polls: Vec<(Vec<PipeStream>, i32, Outcome, Vec<i16>)>,
    pub order: Vec<&'static str>,
    pub native: Vec<Operation>,
    pub injected: usize,
    pub status: usize,
    pub closure: bool,
    pub retired: bool,
    pub retries: usize,
    pub running: usize,
    pub last_offer: usize,
    pub batch: usize,
}
impl Trace {
    pub fn stdout(&self) -> usize {
        self.results.iter().flatten().sum()
    }
    pub fn stderr(&self) -> usize {
        self.diagnostics
            .iter()
            .map(|(_, _, r)| r.unwrap_or(0))
            .sum()
    }
    pub fn accepted(&self) -> usize {
        self.written.iter().flatten().sum()
    }
    fn record(&mut self, x: &FrameExchange, w: &Worker, e: Event<'_>) {
        assert!(
            Instant::now() < w.bound && self.order.len() < 100_000,
            "fixture watchdog"
        );
        let native = w.guard.context.take_trace();
        let tag = match e {
            Event::Batch => {
                assert!(x.terminal.is_none() && !self.retired);
                self.batch = 0;
                "batch"
            },
            Event::Time(deadline, now, budget) => {
                self.deadlines.push(deadline);
                match (budget, now >= deadline) {
                    (true, true) => "skip",
                    (true, false) => "budget",
                    (false, true) => "due",
                    (false, false) => "time",
                }
            },
            Event::Token(token, set) => {
                self.tokens.push((Arc::as_ptr(&token.0) as usize, set));
                if set {
                    "tripped"
                } else {
                    "clear"
                }
            },
            Event::Read(n) => {
                assert!(n > 0 && x.output.is_some());
                self.reads.push((x.cursor.used, x.cursor.body.len(), n));
                "read"
            },
            Event::ReadResult(r) => {
                self.results.push(r);
                "result"
            },
            Event::Committed(n) => {
                assert_eq!(self.results.last(), Some(&Ok(n)));
                "commit"
            },
            Event::Decode => {
                self.decodes += 1;
                "decode"
            },
            Event::Reserve(n) => {
                self.reserves.push(n);
                "reserve"
            },
            Event::Write(offset, b) => {
                assert_eq!(offset, self.write_offset);
                assert!(!b.is_empty());
                self.writes.push((offset, b.len()));
                "write"
            },
            Event::Written(offset, r) => {
                assert_eq!(offset, self.writes.last().unwrap().0);
                self.write_offset += r.unwrap_or(0);
                self.written.push(r);
                "written"
            },
            Event::Diagnostic(final_pass, offer) => {
                assert!(x.stderr.is_some() && (1..=CHUNK).contains(&offer));
                self.last_offer = offer;
                if !final_pass {
                    self.batch += 1;
                    assert!(self.batch <= BATCH);
                }
                "diagnostic"
            },
            Event::DiagnosticResult(final_pass, r) => {
                self.diagnostics.push((final_pass, self.last_offer, r));
                "diagnosed"
            },
            Event::Poll(streams, fds, ms, deadline) => {
                assert_eq!(streams.len(), fds.len());
                assert!((1..=10).contains(&ms));
                self.deadlines.push(deadline);
                assert!(Instant::now() < deadline + Duration::from_secs(1));
                assert_eq!(streams.contains(&PipeStream::Stderr), x.stderr.is_some());
                for (s, fd) in streams.iter().zip(fds) {
                    let (pipe, event) = match s {
                        PipeStream::Stdin => (x.input.as_ref().unwrap().as_raw_fd(), libc::POLLOUT),
                        PipeStream::Stdout => {
                            assert!(!x.cursor.ready());
                            (x.output.as_ref().unwrap().as_raw_fd(), libc::POLLIN)
                        },
                        PipeStream::Stderr => {
                            (x.stderr.as_ref().unwrap().as_raw_fd(), libc::POLLIN)
                        },
                    };
                    assert_eq!((fd.fd, fd.events, fd.revents), (pipe, event, 0));
                }
                self.polls.push((streams.to_vec(), ms, Err(-1), vec![]));
                "poll"
            },
            Event::Polled(streams, fds, result) => {
                assert_eq!(streams.len(), fds.len());
                let last = self.polls.last_mut().unwrap();
                assert_eq!(last.0, streams);
                last.2 = result;
                last.3 = fds.iter().map(|fd| fd.revents).collect();
                "polled"
            },
            Event::Closure => {
                assert!(x.input.is_none());
                self.closure = true;
                self.batch = 0;
                "closure"
            },
            Event::Status => {
                assert!(!self.retired);
                self.status += 1;
                self.batch = 0;
                "status"
            },
            Event::Observed(result) => {
                assert_eq!(
                    native.last(),
                    Some(&Operation::Observe(WaitStage::Status, w.pid, false))
                );
                if matches!(result, Ok(ProcessStatus::Running)) {
                    self.running += 1;
                    "running"
                } else {
                    "observed"
                }
            },
            Event::Retire(_, decision) => {
                assert!(!self.retired && x.input.is_none());
                assert_eq!(self.closure, decision.is_some());
                self.retired = true;
                self.batch = 0;
                "retire"
            },
            Event::Retry => {
                self.retries += 1;
                self.batch = 0;
                "retry"
            },
        };
        self.native.extend(native);
        self.order.push(tag);
    }
}

pub struct Case {
    pub x: FrameExchange,
    pub w: Rc<Worker>,
    pub token: Interrupt,
    trace: Rc<RefCell<Trace>>,
}

impl Case {
    pub fn new(config: Config) -> Self {
        Self::cap(config, 64)
    }
    pub fn cap(config: Config, cap: usize) -> Self {
        Self::with_peer(spawn(config, cap, 45))
    }
    pub fn ordered(config: Config, cap: usize) -> Self {
        Self::with_peer(spawn_with(config, cap, 45, FrameExchange::spawn_ordered))
    }
    fn with_peer((w, peer): (Rc<Worker>, Result<FrameExchange, SetupError>)) -> Self {
        let mut case = Self {
            x: peer.unwrap(),
            w,
            token: Interrupt::default(),
            trace: Rc::default(),
        };
        case.on(|_, _, _, _, _| Action::Pass);
        case
    }
    pub fn on(
        &mut self,
        mut gate: impl FnMut(&FrameExchange, &Worker, &Interrupt, &Trace, Event<'_>) -> Action + 'static,
    ) {
        let (w, token, trace) = (self.w.clone(), self.token.clone(), self.trace.clone());
        self.x.hook.callback = RefCell::new(Box::new(move |x, event| {
            let mut log = trace.borrow_mut();
            log.record(x, &w, event);
            let action = gate(x, &w, &token, &log, event);
            if let Action::Expire(deadline) = action {
                assert_eq!(x.hook.clock.replace(Some(deadline)), None);
                log.order.push("expire");
                return Action::Pass;
            }
            if !matches!(action, Action::Pass) {
                log.injected += 1;
            }
            action
        }));
    }
    pub fn trace(&self) -> Trace {
        let mut log = self.trace.borrow_mut();
        log.native.extend(self.w.guard.context.take_trace());
        log.clone()
    }
    pub fn receive(&mut self) -> Result<Vec<u8>, ExchangeError> {
        self.x.receive(future(), &Interrupt::default())
    }
    pub fn send(&mut self, b: &[u8]) -> Result<(), ExchangeError> {
        self.trace.borrow_mut().write_offset = 0;
        self.x.send(b, future(), &self.token)
    }
    pub fn terminal(&self) -> &Terminal {
        self.x.terminal().unwrap()
    }
    pub fn reaped(&self, exit: NativeExit) {
        assert_reaped(self.w.pid);
        assert!(Instant::now() < self.w.bound);
        check_report(&self.w, &self.terminal().retirement, exit);
        let log = self.trace();
        assert!(log.retired);
        let pid = self.w.pid;
        assert_eq!(log.native.last(), Some(&Operation::Reap(pid)));
        assert_eq!(
            log.native
                .iter()
                .filter(|op| matches!(op, Operation::Observe(WaitStage::Status, ..)))
                .count(),
            log.status
        );
        if log.retries == 0 {
            let mut expected = vec![Operation::Observe(WaitStage::RetirementEntry, pid, false)];
            if exit == NativeExit::Signaled(libc::SIGKILL) {
                expected.extend([
                    Operation::Signal(SignalStep::InitialGroup, -pid, libc::SIGKILL),
                    Operation::Signal(SignalStep::Direct, pid, libc::SIGKILL),
                    confirmation(pid, &self.terminal().retirement.direct),
                ]);
            }
            expected.extend([
                Operation::Signal(SignalStep::FinalGroup, -pid, libc::SIGKILL),
                Operation::Reap(pid),
            ]);
            assert_eq!(log.native[log.status..], expected);
        }
    }
    pub fn killed(&self) {
        self.reaped(NativeExit::Signaled(libc::SIGKILL));
    }
    pub fn exited(&self) {
        self.reaped(NativeExit::Exited(EXIT));
    }
    pub fn stored(&mut self) -> ExchangeError {
        let before = self.trace();
        let facts = format!("{:?}", self.terminal());
        let err = self.receive().unwrap_err();
        assert_eq!(self.trace(), before);
        assert_eq!(format!("{:?}", self.terminal()), facts);
        err
    }
    pub fn refused(&mut self) {
        let before = self.trace();
        let facts = format!("{:?}", self.terminal());
        let err = self
            .x
            .send(b"again", future(), &Interrupt::default())
            .unwrap_err();
        same(&self.terminal().primary, &err);
        assert_eq!(self.trace(), before);
        assert_eq!(format!("{:?}", self.terminal()), facts);
    }
}

pub fn same(a: &ExchangeError, b: &ExchangeError) {
    assert_eq!(format!("{a:?}"), format!("{b:?}"));
    if let Some(source) = a.source() {
        assert!(std::ptr::addr_eq(source, b.source().unwrap()));
    }
}

fn confirmation(pid: libc::pid_t, direct: &SignalOutcome) -> Operation {
    // The group signal alone can account for a SIGKILL exit.
    Operation::Observe(
        WaitStage::Confirmation,
        pid,
        matches!(direct, SignalOutcome::Sent),
    )
}

pub fn check_report(w: &Worker, r: &Retirement, exit: NativeExit) {
    let killed = exit == NativeExit::Signaled(libc::SIGKILL);
    let phase = if killed {
        ObservationPhase::AfterSignalAttempt
    } else {
        ObservationPhase::BeforeSignalAttempt
    };
    assert_eq!(r.observation, Some(ExitObservation { exit, phase }));
    assert!(matches!(r.confirmation, Confirmation::Exited));
    let RetirementOutcome::Reaped(status) = r.outcome else {
        panic!("{r:?}")
    };
    match exit {
        NativeExit::Exited(code) => assert_eq!(status.code(), Some(code)),
        NativeExit::Signaled(sig) => assert_eq!(status.signal(), Some(sig)),
    }
    w.guard.check_guard(|guard| {
        assert_eq!(guard.refusal, None);
        let steps = if killed {
            Config::cleanup_live()
        } else {
            Config::terminal(exit)
        }
        .steps;
        assert_eq!(guard.forwarded.len(), steps.len());
        for (record, step) in guard.forwarded.iter().zip(steps) {
            assert_eq!(record.step, step);
            let actual = match step {
                SignalStep::InitialGroup => &r.initial_group,
                SignalStep::Direct => &r.direct,
                SignalStep::FinalGroup => &r.final_group,
            };
            if step == SignalStep::FinalGroup && guard.live_member.is_some() {
                assert_eq!(record.error, None);
            }
            // Darwin can report EPERM for a group containing only a terminal child.
            assert!(
                signal_matches(record.error, actual),
                "{step:?} outcome {actual:?} differs from native errno {:?}",
                record.error
            );
        }
    });
    if !killed {
        assert!(matches!(r.initial_group, SignalOutcome::Skipped));
        assert!(matches!(r.direct, SignalOutcome::Skipped));
    }
}

#[test]
fn signal_outcomes_and_confirmation_follow_native_results() {
    let failed = |errno| SignalOutcome::Failed(Arc::new(io::Error::from_raw_os_error(errno)));
    for (errno, outcome, blocking) in [
        (None, SignalOutcome::Sent, true),
        (Some(libc::ESRCH), SignalOutcome::Missing, false),
        (Some(libc::EPERM), failed(libc::EPERM), false),
    ] {
        assert!(signal_matches(errno, &outcome));
        assert_eq!(
            confirmation(42, &outcome),
            Operation::Observe(WaitStage::Confirmation, 42, blocking)
        );
    }
    assert!(!signal_matches(Some(libc::EPERM), &failed(libc::EIO)));
    assert!(!signal_matches(Some(libc::ESRCH), &failed(libc::ESRCH)));
    assert!(!signal_matches(None, &SignalOutcome::Skipped));
}
