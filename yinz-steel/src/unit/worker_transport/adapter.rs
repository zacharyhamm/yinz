//! Ordinary stationary peers. Control, acknowledgments and the fuse are
//! independent of all three transport pipes. No helper waits for the leader.
use super::*;
use crate::worker::protocol::tests::{assert_reserve, StreamFault};
use std::{
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::{net::UnixDatagram, process::ExitStatusExt},
    },
    process::ExitStatus,
    sync::atomic::{AtomicBool, AtomicI32, Ordering::SeqCst},
};
use yinz_plugin_protocol::{exchange::Transfer, supervisor::*};

const SCRIPT: &str = r#"
import array,os,signal,socket,sys
signal.signal(signal.SIGALRM, signal.SIG_DFL)
signal.pthread_sigmask(signal.SIG_UNBLOCK, {signal.SIGALRM})
signal.alarm(40)
s=socket.socket(fileno=int(sys.argv[1]))
s.send(str(os.getpid()).encode())
while True:
    data=s.recv(8192)
    op,b=data[:1],data[1:]
    if op==b'x': os._exit(23)
    if op==b'i': os.close(0)
    elif op==b'r':
        got=b''
        while len(got)<len(b):
            piece=os.read(0,len(b)-len(got))
            assert piece
            got+=piece
        assert got==b
    elif op==b'h':
        s.sendmsg([b'h'],[(socket.SOL_SOCKET,socket.SCM_RIGHTS,array.array('i',[int(b)]))])
        continue
    elif op==b'o': assert os.write(1,b)==len(b)
    elif op==b'e': assert os.write(2,b)==len(b)
    else: raise RuntimeError(op)
    s.send(data)
"#;
const CALL: &str = r#"{"Call":{"Render":[1,1]}}"#;
const READY: &str = r#"{"Finished":{"result":{"Ok":"Ready"},"output":"","logs":""}}"#;
const MARKER: &[u8] = b"late marker";
const STATUS: &str = "Steel worker exited with exit status: 23: late marker";
const EOF: &str = "Steel worker exited: late marker";
const LIMIT: Duration = Duration::from_secs(8);

fn text(value: &str) -> Vec<u8> {
    let json = json!({"Finished":{"result":{"Ok":{"Rld0":value}}, "output":"", "logs":""}});
    let wire = legacy_frame(&json.to_string());
    assert!(wire.len() < 512);
    assert_eq!(&wire[..4], &((wire.len() - 4) as u32).to_be_bytes());
    assert_eq!(serde_json::from_slice::<Value>(&wire[4..]).unwrap(), json);
    wire
}
fn command() -> (Command, UnixDatagram, UnixDatagram) {
    let (socket, child) = UnixDatagram::pair().unwrap();
    socket.set_read_timeout(Some(LIMIT)).unwrap();
    socket.set_write_timeout(Some(LIMIT)).unwrap();
    let fd = child.as_raw_fd();
    assert!(fd > 2);
    let mut cmd = Command::new("python3");
    cmd.args(["-I", "-S", "-c", SCRIPT, &fd.to_string()]);
    // The paired descriptor is held through spawn. Only clear CLOEXEC on
    // that child descriptor in the post-fork process.
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    (cmd, socket, child)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    Invalid,
    None,
    Setup,
    Status,
    StatusLost,
    ReapLost,
    Retry,
    Group,
}
#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    Entry(bool),
    Wait(
        WaitStage,
        i32,
        bool,
        Result<Option<NativeExit>, Option<i32>>,
    ),
    Inject(WaitStage, i32),
    Signal(SignalStep, i32, i32, Result<(), i32>),
    Consume(i32, i32, i32),
    Pending,
    Lost(WaitStage),
    Reaped(i32),
    Destroyed,
    Deadline(Instant),
    Stage,
    Send(Instant),
    Receive(Instant),
    Written(Vec<u8>),
    Read(usize, Result<usize, i32>),
    Retain(Vec<u8>, usize, usize),
    Time(Instant, bool),
    Poll(i32, i32),
    Drain(Drain, Result<usize, io::ErrorKind>),
    Header(usize),
    Growth(usize, usize, usize),
    Parsed(usize, usize),
    Decode(Vec<u8>),
    Dispatch,
    Callback,
    Returned,
    Live,
    Exited,
    Expired,
}

#[derive(Debug)]
struct Consumption {
    flags: i32,
    status: Option<ExitStatus>,
    calls: Vec<native_wait::Call>,
}

#[derive(Debug)]
pub(in crate::worker::client) struct Peer {
    socket: UnixDatagram,
    pid: AtomicI32,
    member: AtomicI32,
    fault: Fault,
    armed: AtomicBool,
    injected: AtomicBool,
    final_attempt: AtomicBool,
    consumed: AtomicBool,
    events: Mutex<Vec<Event>>,
    reports: Mutex<Vec<Retirement>>,
    waits: Mutex<Vec<Consumption>>,
    invalid: AtomicBool,
    destroyed: AtomicBool,
    started: Instant,
}
impl Peer {
    fn record(&self, event: Event) {
        self.events.lock().unwrap().push(event);
    }
    // Validate after the operation, outside the supervisor lock. Bad
    // observations must not unwind through cleanup or poison its owner.
    fn history(&self) -> Vec<Event> {
        let events = self.events.lock().unwrap().clone();
        assert!(!self.invalid.load(SeqCst), "{events:?}");
        for wait in self.waits.lock().unwrap().iter() {
            let (last, retries) = wait
                .calls
                .split_last()
                .expect("missing real consuming wait");
            for call in &wait.calls {
                assert_eq!((call.pid, call.flags), (self.pid(), wait.flags));
            }
            assert!(retries
                .iter()
                .all(|c| c.result == -1 && c.error == libc::EINTR));
            assert_eq!(last.result, self.pid());
            assert_eq!(last.status, wait.status.unwrap().into_raw());
        }
        for report in self.reports.lock().unwrap().iter() {
            if matches!(self.fault, Fault::Retry | Fault::ReapLost | Fault::Group) {
                assert_eq!(
                    report.observation,
                    Some(ExitObservation {
                        exit: NativeExit::Exited(23),
                        phase: ObservationPhase::BeforeSignalAttempt
                    })
                );
                if self.fault == Fault::Group {
                    assert!(matches!(report.final_group, SignalOutcome::Sent));
                } else {
                    assert!(
                        matches!(&report.final_group,SignalOutcome::Failed(e) if e.raw_os_error()==Some(libc::EPERM))
                    );
                }
            }
            if let RetirementOutcome::Lost(f) = &report.outcome {
                assert_eq!(f.error.raw_os_error(), Some(libc::ECHILD));
            }
        }
        events
    }
    fn pid(&self) -> i32 {
        self.pid.load(SeqCst)
    }
    fn live(&self) {
        assert!(native_wait::live(self.pid()));
        self.record(Event::Live);
    }
    fn send(&self, op: u8, bytes: &[u8]) {
        let packet = [&[op], bytes].concat();
        assert_eq!(self.socket.send(&packet).unwrap(), packet.len());
        if op != b'x' && op != b'h' {
            let mut ack = [0; 8192];
            let n = self.socket.recv(&mut ack).unwrap();
            assert_eq!(&ack[..n], packet);
        }
    }
    fn write(&self, bytes: &[u8]) {
        self.send(b'o', bytes);
    }
    fn consumed(&self) {
        self.send(b'r', &legacy_frame(CALL));
        self.live();
    }
    fn exit(&self) {
        self.send(b'x', &[]);
        native_wait::terminal(self.pid(), 23, native_scope::now() + 5_000_000_000);
        self.record(Event::Exited);
    }
    fn marked_exit(&self) {
        self.send(b'e', MARKER);
        self.exit();
    }
    fn hold(&self) -> [OwnedFd; 2] {
        (*b"12").map(|fd| {
            self.send(b'h', &[fd]);
            let mut tag = 0u8;
            let mut buffer = [0usize; 16];
            let mut iov = libc::iovec {
                iov_base: std::ptr::addr_of_mut!(tag).cast(),
                iov_len: 1,
            };
            // One descriptor from our private socket. The aligned buffer
            // and single byte remain live until the descriptor is owned.
            unsafe {
                let mut msg: libc::msghdr = std::mem::zeroed();
                msg.msg_iov = &mut iov;
                msg.msg_iovlen = 1;
                msg.msg_control = buffer.as_mut_ptr().cast();
                msg.msg_controllen = std::mem::size_of_val(&buffer) as _;
                assert_eq!(libc::recvmsg(self.socket.as_raw_fd(), &mut msg, 0), 1);
                let header = libc::CMSG_FIRSTHDR(&msg);
                assert!(!header.is_null());
                assert_eq!((*header).cmsg_level, libc::SOL_SOCKET);
                assert_eq!((*header).cmsg_type, libc::SCM_RIGHTS);
                assert_eq!((*header).cmsg_len as usize, libc::CMSG_LEN(4) as usize);
                let writer =
                    OwnedFd::from_raw_fd(libc::CMSG_DATA(header).cast::<i32>().read_unaligned());
                assert_eq!(
                    libc::fcntl(writer.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC),
                    0
                );
                writer
            }
        })
    }

    fn reaped(&self) {
        assert!(self.started.elapsed() < LIMIT);
        reaped(self.pid() as u32);
    }
    fn member_live(&self) -> bool {
        let member = self.member.load(SeqCst);
        member > 1
            && member != self.pid()
            && native_wait::direct(member)
            && unsafe { libc::getpgid(member) } == self.pid()
    }
    fn lost(&self) -> bool {
        matches!(self.fault, Fault::StatusLost | Fault::ReapLost) && self.injected.load(SeqCst)
    }
    fn collect(&self) {
        assert!(self.destroyed.load(SeqCst));
        let pid = self.pid();
        let until = Instant::now() + LIMIT;
        loop {
            let mut status = 0;
            let n = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
            if n == pid {
                assert_eq!(status, 23 << 8);
                break;
            }
            assert!(n == 0 || io::Error::last_os_error().kind() == io::ErrorKind::Interrupted);
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        reaped(pid as u32);
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        // A failure cannot turn into a passing observation via rescue.
        if self.destroyed.load(SeqCst)
            && self.pid() > 1
            && native_wait::peek(self.pid(), libc::WEXITED) != Err(libc::ECHILD)
        {
            let _ = self.socket.send(b"x");
            let until = Instant::now() + LIMIT;
            while Instant::now() < until {
                if unsafe { libc::waitpid(self.pid(), std::ptr::null_mut(), libc::WNOHANG) } != 0 {
                    break;
                }
                std::thread::yield_now();
            }
            if !std::thread::panicking() {
                panic!("independent rescue needed for {:?}", self.pid());
            }
        }
    }
}

impl NativeObserver for Peer {
    fn acquired(&self, pid: u32) {
        assert_eq!(self.pid.swap(pid as i32, SeqCst), 0);
        let mut ack = [0; 32];
        let n = self.socket.recv(&mut ack).unwrap();
        assert_eq!(&ack[..n], pid.to_string().as_bytes());
        self.live();
    }
    fn pipe_flags(&self, stage: PipeStage) -> io::Result<()> {
        if self.fault == Fault::Setup
            && stage.stream == PipeStream::Stdout
            && stage.operation == PipeOperation::SetFlags
        {
            assert!(!self.injected.swap(true, SeqCst));
            return Err(StreamFault::Flush.error());
        }
        Ok(())
    }
    fn entry(&self, status: bool) {
        self.record(Event::Entry(status));
    }
    fn wait(
        &self,
        stage: WaitStage,
        pid: i32,
        blocking: bool,
        native: &mut dyn FnMut() -> io::Result<Option<NativeExit>>,
    ) -> io::Result<Option<NativeExit>> {
        if pid != self.pid() || self.lost() || self.consumed.load(SeqCst) {
            self.invalid.store(true, SeqCst);
            self.record(Event::Inject(stage, libc::EPERM));
            return Err(io::Error::from_raw_os_error(libc::EPERM));
        }
        if self.armed.load(SeqCst)
            && stage == WaitStage::Status
            && matches!(self.fault, Fault::StatusLost | Fault::Status)
            && !self.injected.swap(true, SeqCst)
        {
            if !native_wait::live(pid) {
                self.invalid.store(true, SeqCst);
            }
            self.record(Event::Inject(
                stage,
                if self.fault == Fault::StatusLost {
                    libc::ECHILD
                } else {
                    0
                },
            ));
            return Err(if self.fault == Fault::StatusLost {
                io::Error::from_raw_os_error(libc::ECHILD)
            } else {
                StreamFault::Write.error()
            });
        }
        let r = native();
        self.record(Event::Wait(
            stage,
            pid,
            blocking,
            r.as_ref().copied().map_err(io::Error::raw_os_error),
        ));
        r
    }
    fn signal(
        &self,
        step: SignalStep,
        selector: i32,
        signal: i32,
        native: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<()> {
        let pid = self.pid();
        let target = if step == SignalStep::Direct {
            pid
        } else {
            -pid
        };
        let allowed = pid > 1
            && pid != unsafe { libc::getpgrp() }
            && selector == target
            && signal == libc::SIGKILL
            && !self.lost()
            && !self.consumed.load(SeqCst)
            && match self.fault {
                Fault::StatusLost | Fault::ReapLost | Fault::Retry => false,
                Fault::Group => {
                    step == SignalStep::FinalGroup
                        && !self.final_attempt.swap(true, SeqCst)
                        && self.member_live()
                        && native_wait::peek(pid, libc::WEXITED) == Ok(Some(23))
                },
                _ => true,
            };
        let result = if allowed {
            native()
        } else {
            if !matches!(self.fault, Fault::Retry | Fault::ReapLost)
                || step != SignalStep::FinalGroup
                || selector != -pid
                || signal != libc::SIGKILL
                || self.injected.load(SeqCst)
            {
                self.invalid.store(true, SeqCst);
            }
            Err(io::Error::from_raw_os_error(libc::EPERM))
        };
        self.record(Event::Signal(
            step,
            selector,
            signal,
            result
                .as_ref()
                .map(|_| ())
                .map_err(|e| e.raw_os_error().unwrap()),
        ));
        result
    }
    fn consume(
        &self,
        pid: u32,
        nonblocking: bool,
        native: &mut dyn FnMut() -> io::Result<Option<ExitStatus>>,
    ) -> io::Result<Option<ExitStatus>> {
        if pid as i32 != self.pid() || self.lost() || self.consumed.load(SeqCst) {
            self.invalid.store(true, SeqCst);
            self.record(Event::Inject(WaitStage::Reap, libc::EPERM));
            return Err(io::Error::from_raw_os_error(libc::EPERM));
        }
        if matches!(self.fault, Fault::Retry | Fault::ReapLost) && !self.injected.swap(true, SeqCst)
        {
            if !nonblocking || native_wait::peek(self.pid(), libc::WEXITED) != Ok(Some(23)) {
                self.invalid.store(true, SeqCst);
            }
            let errno = if self.fault == Fault::Retry {
                libc::EIO
            } else {
                libc::ECHILD
            };
            self.record(Event::Inject(WaitStage::Reap, errno));
            return Err(io::Error::from_raw_os_error(errno));
        }
        let (result, calls) = native_wait::traced_wait(native);
        let flags = if nonblocking { libc::WNOHANG } else { 0 };
        if let Some(last) = calls.last() {
            self.consumed.store(last.result == self.pid(), SeqCst);
            self.record(Event::Consume(last.result, last.flags, last.status));
        }
        self.waits.lock().unwrap().push(Consumption {
            flags,
            status: result.as_ref().ok().copied().flatten(),
            calls,
        });
        result
    }
    fn outcome(&self, r: &Retirement) {
        self.reports.lock().unwrap().push(r.clone());
        self.record(match &r.outcome {
            RetirementOutcome::Lost(f) => Event::Lost(f.stage),
            RetirementOutcome::Reaped(s) => Event::Reaped(s.into_raw()),
            RetirementOutcome::Pending(_) => Event::Pending,
        });
    }
    fn reap_pending(&self) {
        if native_wait::peek(self.pid(), libc::WEXITED) != Ok(Some(23)) {
            self.invalid.store(true, SeqCst);
        }
        self.record(Event::Pending);
    }
    fn destroyed(&self) {
        if self.destroyed.swap(true, SeqCst) {
            self.invalid.store(true, SeqCst);
        }
        self.record(Event::Destroyed);
    }
}

impl Peer {
    pub(in crate::worker::client) fn ready(&self) {
        self.live();
        self.write(&legacy_frame(if self.fault == Fault::Invalid {
            r#"{"Finished":{"result":{"Ok":"Unit"},"output":"","logs":""}}"#
        } else {
            READY
        }));
    }
}

enum Gate {
    Quiet,
    Prefix(Vec<u8>, Vec<u8>, bool),
    PrefixInterrupt(InterruptHandle),
    Reply(Vec<u8>),
    Idle(Vec<u8>),
    Fragment(Vec<u8>, usize),
    Exit,
    Interrupt(yinz_test_support::Watched<u8>),
    WriteExit,
    Error(Option<PipeStream>, StreamFault),
    Body,
    Reserve(Vec<u8>),
    Expire(Vec<u8>, bool),
}
#[derive(Debug)]
struct Marker(Arc<()>);
impl std::fmt::Display for Marker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("live read failure")
    }
}
impl std::error::Error for Marker {}

pub(in crate::worker::client) struct Watch {
    peer: Arc<Peer>,
    gate: Gate,
    first: bool,
    deadline: Option<Instant>,
    pub(in crate::worker::client) now: Option<Instant>,
    marker: Arc<()>,
    injected: bool,
}
impl Watch {
    pub(in crate::worker::client) fn deadline(&mut self, start: Instant, d: Instant) {
        assert_eq!(d, start + Duration::from_secs(30));
        if self.deadline.is_some() {
            // The refused second call creates its budget but cannot stage or transfer.
            assert!(
                self.peer.injected.load(SeqCst)
                    || self
                        .peer
                        .history()
                        .iter()
                        .any(|e| matches!(e, Event::Reaped(_)))
            );
            return;
        }
        self.deadline = Some(d);
        self.peer.record(Event::Deadline(d));
    }
    pub(in crate::worker::client) fn stage(&self, request: &Request) {
        assert!(matches!(request, Request::Call(Operation::Render(1, 1))));
        self.peer.record(Event::Stage);
    }
    pub(in crate::worker::client) fn decode(&self, payload: &[u8]) {
        self.peer.record(Event::Decode(payload.to_vec()));
    }
    pub(in crate::worker::client) fn dispatch(&self, response: &Response) {
        if let Gate::PrefixInterrupt(handle) = &self.gate {
            assert!(matches!(response, Response::Prefix(_)));
            handle.interrupt();
        } else if let Gate::Prefix(_, terminal, _) = &self.gate {
            if matches!(response, Response::Prefix(_)) && !terminal.is_empty() {
                self.peer.write(terminal);
            }
        } else if !matches!((&self.gate, response), (Gate::Idle(_), Response::Prefix(_))) {
            assert!(matches!(
                response,
                Response::Finished(Finished {
                    result: Arm::Ok(Output::RenderBeforeLoad(_)),
                    ..
                })
            ));
        }
        self.peer.record(Event::Dispatch);
    }
    pub(in crate::worker::client) fn before(
        &mut self,
        stream: Option<PipeStream>,
    ) -> io::Result<()> {
        if stream == Some(PipeStream::Stdout) && std::mem::take(&mut self.first) {
            self.peer.consumed();
            match &self.gate {
                Gate::PrefixInterrupt(_) => self
                    .peer
                    .write(&legacy_frame(r#"{"Prefix":{"Err":"interrupted"}}"#)),
                Gate::Prefix(bytes, ..)
                | Gate::Reply(bytes)
                | Gate::Reserve(bytes)
                | Gate::Expire(bytes, _) => self.peer.write(bytes),
                Gate::Body => {
                    self.peer.write(&text("body")[..6]);
                    return Ok(());
                },
                _ => {},
            }
        }
        let fault = match self.gate {
            Gate::Error(which, f) if stream == which => Some(f),
            Gate::Body if stream == Some(PipeStream::Stdout) => Some(StreamFault::Body),
            _ => None,
        };
        if let Some(f) = fault {
            assert!(!std::mem::replace(&mut self.injected, true));
            return Err(f.error());
        }
        Ok(())
    }
    pub(in crate::worker::client) fn reserve(
        &mut self,
        len: usize,
        n: usize,
        cap: usize,
    ) -> Result<(), TryReserveError> {
        self.peer.record(Event::Growth(len, n, cap));
        if matches!(self.gate, Gate::Reserve(_)) {
            assert!(!std::mem::replace(&mut self.injected, true));
            return Err(capacity_overflow());
        }
        Ok(())
    }
    pub(in crate::worker::client) fn diagnostic(
        &mut self,
        site: Drain,
        pipe: &mut ChildStderr,
        buf: &mut [u8],
    ) -> io::Result<usize> {
        let result = if self.now.is_some() && matches!(self.gate, Gate::Expire(_, true)) {
            assert_eq!(site, Drain::Live);
            assert!(!std::mem::replace(&mut self.injected, true));
            Err(io::Error::other(Marker(self.marker.clone())))
        } else {
            pipe.read(buf)
        };
        self.peer.record(Event::Drain(
            site,
            result.as_ref().copied().map_err(io::Error::kind),
        ));
        result
    }
    pub(in crate::worker::client) fn observe(&mut self, event: &Transfer<'_>) {
        let p = &self.peer;
        match *event {
            Transfer::Send(d) => p.record(Event::Send(d)),
            Transfer::Receive(d) => p.record(Event::Receive(d)),
            Transfer::Write(_, bytes, r) => {
                if let Ok(n) = r {
                    p.record(Event::Written(bytes[..*n].to_vec()));
                }
                if matches!(self.gate, Gate::WriteExit)
                    && r.as_ref()
                        .is_err_and(|e| e.raw_os_error() == Some(libc::EPIPE))
                {
                    p.marked_exit();
                }
            },
            Transfer::Read(offer, r, _) => {
                p.record(Event::Read(
                    offer,
                    r.as_ref()
                        .copied()
                        .map_err(|e| e.raw_os_error().unwrap_or(-1)),
                ));
                if matches!(self.gate, Gate::Exit)
                    && r.as_ref()
                        .is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock)
                {
                    p.marked_exit();
                    if p.fault == Fault::Group {
                        assert!(p.member_live());
                    }
                }
            },
            Transfer::Retained(bytes, header, body, stdout) => {
                p.record(Event::Retain(bytes.to_vec(), header, body));
                match &self.gate {
                    Gate::Prefix(_, terminal, true) if bytes == terminal => {
                        let deadline = self.deadline.unwrap();
                        assert!(self.now.replace(deadline).is_none());
                        p.record(Event::Expired);
                    },
                    Gate::Expire(wire, _) => {
                        assert_eq!(bytes, wire);
                        p.live();
                        let d = self.deadline.unwrap();
                        assert!(Instant::now() < d && self.now.replace(d).is_none());
                        assert!(self.now.unwrap() >= d);
                        p.record(Event::Expired);
                    },
                    Gate::Fragment(wire, split) if header == 0 => {
                        assert_eq!(bytes, &wire[..*split]);
                        assert_eq!(crate::worker::diagnostics::queued(stdout), 0);
                        p.live();
                        p.write(&wire[*split..]);
                        p.exit();
                        assert_eq!(
                            crate::worker::diagnostics::queued(stdout),
                            wire.len() - split
                        );
                        assert!(Instant::now() < self.deadline.unwrap());
                    },
                    _ => {},
                }
            },
            Transfer::Time(now, d) => p.record(Event::Time(d, now >= d)),
            Transfer::Header(size) => p.record(Event::Header(size.payload_len())),
            Transfer::Parsed(h, b) => p.record(Event::Parsed(h, b)),
            Transfer::Poll(writing, fds, ms, result, _, _) => {
                assert!(!writing);
                p.record(Event::Poll(ms, result));
                if result == 0 && ms > 0 {
                    assert!(fds.iter().all(|fd| fd.revents == 0));
                    p.live();
                    match &self.gate {
                        Gate::Idle(bytes) => {
                            if !bytes.is_empty() {
                                p.write(bytes);
                            }
                            p.marked_exit();
                        },
                        Gate::Fragment(bytes, split) => {
                            p.write(&bytes[..*split]);
                            p.live();
                        },
                        Gate::Interrupt(gate) => {
                            *gate.lock() = 1;
                            gate.wait_until(
                                "interrupt returned and reaped the leader",
                                LIMIT,
                                |state| (*state == 2).then_some(()),
                            );
                        },
                        _ => panic!("unexpected idle poll"),
                    }
                }
            },
        }
    }
}

fn start(fault: Fault) -> (Arc<Peer>, Result<WorkerRuntime>) {
    let (cmd, socket, _child) = command();
    let p = Arc::new(Peer {
        socket,
        pid: 0.into(),
        member: 0.into(),
        fault,
        armed: false.into(),
        injected: false.into(),
        final_attempt: false.into(),
        consumed: false.into(),
        events: Mutex::default(),
        reports: Mutex::default(),
        waits: Mutex::default(),
        invalid: false.into(),
        destroyed: false.into(),
        started: Instant::now(),
    });
    let callbacks = p.clone();
    let runtime = WorkerRuntime::spawn(
        cmd,
        Box::new(move |_| {
            callbacks.record(Event::Callback);
            bail!("unexpected callback")
        }),
        transport::Fixture::Observed(p.clone()),
        None,
    );
    (p, runtime)
}

fn fixture(fault: Fault, gate: Gate) -> (Arc<Peer>, WorkerRuntime, InterruptHandle) {
    let (p, result) = start(fault);
    let mut w = result.unwrap();
    assert_eq!(w.process_id(), p.pid() as u32);
    assert_eq!(w.transport.0.cursor(), (0, 0, None));
    assert!(w.transport.pending().is_empty() && w.diagnostics.terminal().is_none());
    p.live();
    p.events.lock().unwrap().clear();
    p.armed.store(true, SeqCst);
    w.probe = Some(Probe {
        watch: Some(Watch {
            peer: p.clone(),
            gate,
            first: true,
            deadline: None,
            now: None,
            marker: Arc::new(()),
            injected: false,
        }),
        ..Default::default()
    });
    let h = w.interruption_handle();
    (p, w, h)
}

fn operations(p: &Peer) -> Vec<Event> {
    p.history()
        .into_iter()
        .filter(|e| {
            matches!(
                e,
                Event::Wait(..) | Event::Signal(..) | Event::Consume(..) | Event::Inject(..)
            )
        })
        .collect()
}
fn refused(w: &mut WorkerRuntime) {
    let before = w.probe.as_ref().unwrap().io;
    assert!(w.render(1, 1).is_err());
    assert_eq!(before, w.probe.as_ref().unwrap().io);
}
fn finish(p: &Peer, w: WorkerRuntime, h: InterruptHandle) {
    let before = operations(p);
    h.interrupt();
    h.interrupt();
    assert_eq!(operations(p), before);
    drop(w);
    assert!(!p.destroyed.load(SeqCst));
    assert_eq!(operations(p), before);
    h.interrupt();
    drop(h);
    assert_eq!(operations(p), before);
    assert!(p.destroyed.load(SeqCst));
    assert_eq!(p.history().last(), Some(&Event::Destroyed));
}
fn killed(p: &Peer) {
    p.reaped();
    let ops = operations(p);
    assert_eq!(
        ops.iter()
            .filter(|e| matches!(e, Event::Consume(..)))
            .collect::<Vec<_>>(),
        [&Event::Consume(p.pid(), 0, libc::SIGKILL)]
    );
    assert!(ops.contains(&Event::Signal(
        SignalStep::InitialGroup,
        -p.pid(),
        libc::SIGKILL,
        Ok(())
    )));
}
fn fatal(p: &Peer, mut w: WorkerRuntime, h: InterruptHandle) {
    killed(p);
    let before = p.history();
    refused(&mut w);
    assert_eq!(p.history(), before);
    finish(p, w, h);
}
fn os_error(e: &anyhow::Error, context: &str, errno: i32) {
    assert_eq!(e.to_string(), context);
    let cause = e.downcast_ref::<io::Error>().unwrap();
    assert_eq!(cause.raw_os_error(), Some(errno));
    assert_eq!(cause.kind(), io::Error::from_raw_os_error(errno).kind());
    assert_eq!(e.chain().count(), 2);
    assert!(std::ptr::eq(
        cause,
        e.chain()
            .nth(1)
            .unwrap()
            .downcast_ref::<io::Error>()
            .unwrap()
    ));
}

#[test]
fn invalid_ready_retires_initialized_supervisor() {
    let (p, result) = start(Fault::Invalid);
    assert_eq!(
        result.err().unwrap().to_string(),
        "unexpected Steel worker startup response"
    );
    killed(&p);
    assert!(p.destroyed.load(SeqCst));
}
#[test]
fn inflight_decode_error_retires_worker() {
    let (p, mut w, h) = fixture(Fault::None, Gate::Reply(legacy_frame("{")));
    let err = w.render(1, 1).unwrap_err();
    assert_eq!(err.to_string(), "decode Steel worker response");
    assert_eq!(err.chain().count(), 2);
    let cause = err.downcast_ref::<serde_json::Error>().unwrap();
    assert_eq!(cause.classify(), serde_json::error::Category::Eof);
    assert_eq!((cause.line(), cause.column()), (1, 1));
    fatal(&p, w, h);
}

#[test]
fn live_epipe() {
    for exit in [false, true] {
        let (p, mut w, h) = fixture(
            Fault::None,
            if exit { Gate::WriteExit } else { Gate::Quiet },
        );
        p.send(b'i', &[]);
        p.live();
        os_error(
            &w.render(1, 1).unwrap_err(),
            "write Steel worker request",
            libc::EPIPE,
        );
        if exit {
            p.reaped();
            assert!(operations(&p).contains(&Event::Consume(p.pid(), libc::WNOHANG, 23 << 8)));
            finish(&p, w, h);
        } else {
            fatal(&p, w, h);
        }
    }
}

#[test]
fn exited_eof() {
    let (p, mut w, h) = fixture(Fault::None, Gate::Quiet);
    w.probe.as_mut().unwrap().watch.as_mut().unwrap().first = false;
    p.marked_exit();
    let e = w.receive(Instant::now() + DEADLINE).err().unwrap();
    assert_eq!(e.to_string(), EOF);
    assert_eq!(native_wait::peek(p.pid(), libc::WEXITED), Ok(Some(23)));
    drop(w);
    p.reaped();
    drop(h);
}
#[test]
fn pre_write_exit() {
    let (p, mut w, h) = fixture(Fault::None, Gate::Quiet);
    p.marked_exit();
    assert_eq!(w.render(1, 1).unwrap_err().to_string(), STATUS);
    assert_eq!(w.probe.as_ref().unwrap().io.writes, 0);
    p.reaped();
    finish(&p, w, h);
}
#[test]
fn quiet_exit() {
    let (p, mut w, h) = fixture(Fault::None, Gate::Exit);
    let _writers = p.hold();
    assert_eq!(w.render(1, 1).unwrap_err().to_string(), STATUS);
    p.reaped();
    finish(&p, w, h);
}
#[test]
fn quiet_interrupt() {
    let (p, mut w, h) = fixture(Fault::None, Gate::Quiet);
    let _writers = p.hold();
    let gate = yinz_test_support::Watched::new(0);
    w.probe.as_mut().unwrap().watch.as_mut().unwrap().gate = Gate::Interrupt(gate.clone());
    std::thread::scope(|scope| {
        let call = scope.spawn(|| w.render(1, 1));
        gate.wait_until("idle receive poll", LIMIT, |state| {
            (*state == 1).then_some(())
        });
        h.interrupt();
        p.reaped();
        *gate.lock() = 2;
        assert!(call.join().unwrap().is_err());
    });
    killed(&p);
    refused(&mut w);
    finish(&p, w, h);
}
#[test]
fn idle_interrupt_and_drop() {
    for interrupt in [true, false] {
        let (p, mut w, h) = fixture(Fault::None, Gate::Quiet);
        if interrupt {
            h.interrupt();
            killed(&p);
            let before = w.probe.as_ref().unwrap().io;
            let status = ExitStatus::from_raw(libc::SIGKILL);
            assert_eq!(
                w.render(1, 1).unwrap_err().to_string(),
                format!("Steel worker exited with {status}: ")
            );
            assert_eq!(before, w.probe.as_ref().unwrap().io);
        }
        drop(w);
        killed(&p);
        let ops = operations(&p);
        h.interrupt();
        h.interrupt();
        drop(h);
        assert_eq!(operations(&p), ops);
        assert!(p.destroyed.load(SeqCst));
    }
}

fn idle(bytes: Vec<u8>, expected: Option<&str>) {
    let (p, mut w, h) = fixture(Fault::None, Gate::Idle(bytes.clone()));
    let result = w.render(1, 1);
    match expected {
        Some(value) => assert_eq!(result.unwrap().result.unwrap().frame.unwrap(), value),
        None => assert_eq!(result.unwrap_err().to_string(), EOF),
    }
    let log = p.history();
    let index = log
        .iter()
        .position(|e| matches!(e,Event::Poll(ms,0) if *ms>0))
        .unwrap();
    assert!(log[..index].contains(&Event::Read(8192, Err(libc::EAGAIN))));
    assert_eq!(
        log[index..]
            .iter()
            .find(|e| matches!(e, Event::Entry(_) | Event::Read(..))),
        Some(&Event::Read(8192, Ok(bytes.len())))
    );
    if expected.is_some() {
        assert_eq!(native_wait::peek(p.pid(), libc::WEXITED), Ok(Some(23)));
    } else {
        p.reaped();
    }
    drop(w);
    p.reaped();
    drop(h);
}
#[test]
fn idle_reply() {
    idle(text("after idle"), Some("after idle"));
}
#[test]
fn idle_eof() {
    idle(vec![], None);
}
#[test]
fn partial_eof() {
    for split in [2, 6] {
        idle(text("partial")[..split].to_vec(), None);
    }
}

#[test]
fn io_causes() {
    let (p, result) = start(Fault::Setup);
    let err = result.err().unwrap();
    StreamFault::Flush.assert_cause(&err, "set Steel worker pipe nonblocking");
    assert_eq!(err.chain().count(), 2);
    assert!(p.injected.load(SeqCst));
    killed(&p);
    for (fault, gate, source, context) in [
        (
            Fault::None,
            Gate::Error(Some(PipeStream::Stdout), StreamFault::Header),
            StreamFault::Header,
            "read Steel worker response",
        ),
        (
            Fault::None,
            Gate::Body,
            StreamFault::Body,
            "read Steel worker response",
        ),
        (
            Fault::None,
            Gate::Error(Some(PipeStream::Stdin), StreamFault::Write),
            StreamFault::Write,
            "write Steel worker request",
        ),
        (
            Fault::None,
            Gate::Error(None, StreamFault::Flush),
            StreamFault::Flush,
            "poll Steel worker pipes",
        ),
        (
            Fault::Status,
            Gate::Quiet,
            StreamFault::Write,
            "check Steel worker exit",
        ),
    ] {
        let (p, mut w, h) = fixture(fault, gate);
        let err = w.render(1, 1).unwrap_err();
        source.assert_cause(&err, context);
        assert_eq!(err.chain().count(), 2);
        assert!(
            w.probe.as_ref().unwrap().watch.as_ref().unwrap().injected || p.injected.load(SeqCst)
        );
        fatal(&p, w, h);
    }
}

#[test]
fn read_ahead_pair() {
    let (p, mut w, h) = fixture(Fault::None, Gate::Quiet);
    let deadline = Instant::now() + DEADLINE;
    w.send_frame(&legacy_frame(CALL), deadline).unwrap();
    p.consumed();
    let second = text("second");
    let pair = [text("first"), second.clone()].concat();
    assert!(pair.len() < 512);
    p.write(&pair);
    w.probe.as_mut().unwrap().watch.as_mut().unwrap().first = false;
    assert!(
        matches!(w.receive(deadline).unwrap(),Response::Finished(Finished { result:Arm::Ok(Output::RenderBeforeLoad(v)), .. }) if v=="first")
    );
    assert_eq!(*w.transport.pending(), second);
    assert!(p.history().contains(&Event::Retain(pair, 0, 0)));
    let before = w.probe.as_ref().unwrap().io;
    assert_eq!(before.stdout_reads, 1);
    assert!(
        matches!(w.receive(deadline).unwrap(),Response::Finished(Finished { result:Arm::Ok(Output::RenderBeforeLoad(v)), .. }) if v=="second")
    );
    assert!(w.transport.pending().is_empty());
    let probe = w.probe.as_ref().unwrap();
    assert_eq!(probe.io, before);
    assert_eq!((probe.body_appends, probe.decodes), (1, 2));
    p.live();
    drop(w);
    p.reaped();
    drop(h);
}

fn quiet_history(p: &Peer) -> Vec<Event> {
    let log = p.history();
    let start = log.iter().position(|e| *e == Event::Exited).unwrap();
    log[start..]
        .iter()
        .filter(|e| {
            matches!(
                e,
                Event::Entry(_)
                    | Event::Wait(..)
                    | Event::Signal(..)
                    | Event::Inject(..)
                    | Event::Consume(..)
                    | Event::Pending
                    | Event::Lost(_)
                    | Event::Reaped(_)
            )
        })
        .cloned()
        .collect()
}
fn natural(p: &Peer) -> Vec<Event> {
    let exit = Ok(Some(NativeExit::Exited(23)));
    vec![
        Event::Entry(true),
        Event::Wait(WaitStage::Status, p.pid(), false, exit),
        Event::Wait(WaitStage::RetirementEntry, p.pid(), false, exit),
        Event::Signal(
            SignalStep::FinalGroup,
            -p.pid(),
            libc::SIGKILL,
            if p.fault == Fault::Group {
                Ok(())
            } else {
                Err(libc::EPERM)
            },
        ),
    ]
}
struct Member(Child);
impl Drop for Member {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let until = Instant::now() + LIMIT;
            while matches!(self.0.try_wait(), Ok(None)) && Instant::now() < until {
                std::thread::yield_now();
            }
            if !std::thread::panicking() {
                panic!("member needed rescue");
            }
        }
    }
}
#[test]
fn attached_final_group_before_reap() {
    let (p, mut w, h) = fixture(Fault::Group, Gate::Exit);
    let _writers = p.hold();
    let (mut cmd, socket, _child) = command();
    let mut member = Member(cmd.process_group(p.pid()).spawn().unwrap());
    let mut ack = [0; 32];
    let n = socket.recv(&mut ack).unwrap();
    let pid = member.0.id();
    assert_eq!(&ack[..n], pid.to_string().as_bytes());
    p.member.store(pid as i32, SeqCst);
    p.live();
    assert!(p.member_live());
    assert_eq!(w.render(1, 1).unwrap_err().to_string(), STATUS);
    let mut expected = natural(&p);
    expected.extend([
        Event::Consume(p.pid(), libc::WNOHANG, 23 << 8),
        Event::Reaped(23 << 8),
        Event::Entry(false),
        Event::Reaped(23 << 8),
    ]);
    assert_eq!(quiet_history(&p), expected);
    p.reaped();
    loop {
        assert!(p.started.elapsed() < LIMIT);
        if let Some(status) = member.0.try_wait().unwrap() {
            assert_eq!(status.signal(), Some(libc::SIGKILL));
            break;
        }
        std::thread::yield_now();
    }
    reaped(pid);
    finish(&p, w, h);
}

fn wait_fault(fault: Fault) {
    let status = fault == Fault::StatusLost;
    let (p, mut w, h) = fixture(fault, if status { Gate::Quiet } else { Gate::Exit });
    let _writers = p.hold();
    let errno = if fault == Fault::Retry {
        libc::EIO
    } else {
        libc::ECHILD
    };
    let err = w.render(1, 1).unwrap_err();
    os_error(&err, "check Steel worker exit", errno);
    let lost = if status {
        WaitStage::Status
    } else {
        WaitStage::Reap
    };
    assert!(p.injected.load(SeqCst));
    if status {
        assert_eq!(w.probe.as_ref().unwrap().io.writes, 0);
        assert_eq!(
            operations(&p),
            [Event::Inject(WaitStage::Status, libc::ECHILD)]
        );
        assert!(p.history().ends_with(&[
            Event::Entry(true),
            Event::Inject(lost, errno),
            Event::Lost(lost),
            Event::Entry(false),
            Event::Lost(lost)
        ]));
    } else {
        let mut expected = natural(&p);
        expected.push(Event::Inject(lost, errno));
        if fault == Fault::Retry {
            expected.extend([
                Event::Pending,
                Event::Entry(false),
                Event::Consume(p.pid(), libc::WNOHANG, 23 << 8),
                Event::Reaped(23 << 8),
            ]);
            p.reaped();
        } else {
            expected.extend([Event::Lost(lost), Event::Entry(false), Event::Lost(lost)]);
        }
        assert_eq!(quiet_history(&p), expected);
    }
    assert!(!p.history().contains(&Event::Callback));
    let before = p.history();
    refused(&mut w);
    assert_eq!(p.history(), before);
    finish(&p, w, h);
    let outcome = if fault == Fault::Retry {
        Event::Reaped(23 << 8)
    } else {
        Event::Lost(lost)
    };
    let mut tail = Vec::new();
    for _ in 0..5 {
        tail.extend([Event::Entry(false), outcome.clone()]);
    }
    tail.push(Event::Destroyed);
    assert_eq!(p.history()[before.len()..], tail);
    if fault != Fault::Retry {
        assert!(p.started.elapsed() < LIMIT);
        if status {
            p.live();
            p.exit();
        }
        assert_eq!(native_wait::peek(p.pid(), libc::WEXITED), Ok(Some(23)));
        p.collect();
    }
}
#[test]
fn attached_status_echild() {
    wait_fault(Fault::StatusLost);
}
#[test]
fn attached_reap_echild() {
    wait_fault(Fault::ReapLost);
}
#[test]
fn attached_reap_retry() {
    wait_fault(Fault::Retry);
}

#[test]
fn attached_body_reserve_failure() {
    let wire = text("withheld tail");
    let part = wire[..9].to_vec();
    let (p, mut w, h) = fixture(Fault::None, Gate::Reserve(part.clone()));
    let err = w.render(1, 1).unwrap_err();
    assert_reserve(&err, Phase::ParentResponse);
    let log = p.history();
    assert!(log.contains(&Event::Retain(part, 0, 0)));
    assert!(log.windows(2).any(|e| e
        == [
            Event::Header(wire.len() - 4),
            Event::Growth(wire.len() - 4, 5, 0)
        ]));
    assert_eq!(w.transport.0.cursor(), (4, 0, Some(wire.len() - 4)));
    assert_eq!(w.probe.as_ref().unwrap().io.stdout_reads, 1);
    assert!(!log
        .iter()
        .any(|e| matches!(e, Event::Decode(_) | Event::Callback | Event::Parsed(..))));
    fatal(&p, w, h);
}

fn call_budget(log: &[Event]) -> Instant {
    let [Event::Deadline(d), Event::Stage, ..] = log else {
        panic!("{log:?}")
    };
    let send = &log[..log
        .iter()
        .position(|e| matches!(e, Event::Receive(_)))
        .unwrap()];
    assert_eq!(log[send.len()], Event::Receive(*d));
    assert!(send.contains(&Event::Send(*d)));
    assert!(send.iter().all(|e| match e {
        Event::Time(t, expired) => t == d && !expired,
        Event::Send(t) => t == d,
        Event::Read(..)
        | Event::Poll(..)
        | Event::Callback
        | Event::Decode(_)
        | Event::Dispatch => false,
        _ => true,
    }));
    assert_eq!(
        send.last(),
        Some(&Event::Drain(Drain::Live, Err(io::ErrorKind::WouldBlock)))
    );
    let written: Vec<u8> = log
        .iter()
        .filter_map(|e| {
            if let Event::Written(bytes) = e {
                Some(bytes.clone())
            } else {
                None
            }
        })
        .flatten()
        .collect();
    assert_eq!(written, legacy_frame(CALL));
    *d
}

fn expiry(fault: bool) {
    for wire in [
        text("late text"),
        legacy_frame(r#"{"HostCall":"late command"}"#),
    ] {
        assert!(wire.len() < 512 && wire.len() > 4);
        assert_eq!(&wire[..4], &((wire.len() - 4) as u32).to_be_bytes());
        let _: Response = serde_json::from_slice(&wire[4..]).unwrap();
        let (p, mut w, h) = fixture(Fault::None, Gate::Expire(wire.clone(), fault));
        let error = w.render(1, 1).unwrap_err();
        let log = p.history();
        let d = call_budget(&log);
        let probe = w.probe.as_ref().unwrap();
        let watch = probe.watch.as_ref().unwrap();
        assert_eq!(watch.now, Some(d));
        assert_eq!(watch.injected, fault);
        assert_eq!(
            (
                probe.io.stdout_reads,
                probe.io.polls,
                probe.decodes,
                probe.stages.len()
            ),
            (1, 0, 0, 1)
        );
        let mut expected = vec![
            Event::Receive(d),
            Event::Live,
            Event::Read(8192, Ok(wire.len())),
            Event::Retain(wire, 0, 0),
            Event::Live,
            Event::Expired,
        ];
        if fault {
            assert_eq!(error.to_string(), "read Steel worker diagnostics");
            assert_eq!(error.chain().count(), 2);
            let cause = error.downcast_ref::<io::Error>().unwrap();
            assert_eq!(cause.kind(), io::ErrorKind::Other);
            let marker = cause.get_ref().unwrap().downcast_ref::<Marker>().unwrap();
            assert!(Arc::ptr_eq(&marker.0, &watch.marker));
            expected.push(Event::Drain(Drain::Live, Err(io::ErrorKind::Other)));
        } else {
            assert_eq!(
                error.to_string(),
                "Steel worker exceeded 30 second deadline"
            );
            assert_eq!(error.chain().count(), 1);
            expected.extend([
                Event::Drain(Drain::Live, Err(io::ErrorKind::WouldBlock)),
                Event::Time(d, true),
            ]);
        }
        expected.push(Event::Entry(false));
        let start = log
            .iter()
            .position(|e| matches!(e, Event::Receive(_)))
            .unwrap();
        assert!(log[start..].starts_with(&expected), "{log:?}");
        assert!(!log.iter().any(|e| matches!(
            e,
            Event::Decode(_)
                | Event::Dispatch
                | Event::Parsed(..)
                | Event::Header(_)
                | Event::Callback
                | Event::Drain(Drain::Eof | Drain::Status, _)
        )));
        fatal(&p, w, h);
    }
}
#[test]
fn attached_positive_read_deadline() {
    expiry(false);
}
#[test]
fn attached_positive_read_live_fault() {
    expiry(true);
}

#[test]
fn attached_fragment_before_exit_probe() {
    for split in [2, 6] {
        let expected = format!("split at {split}");
        let wire = text(&expected);
        let (p, mut w, h) = fixture(Fault::None, Gate::Fragment(wire.clone(), split));
        assert_eq!(
            w.render(1, 1).unwrap().result.unwrap().frame.unwrap(),
            expected
        );
        p.record(Event::Returned);
        assert_eq!(native_wait::peek(p.pid(), libc::WEXITED), Ok(Some(23)));
        assert!(w.transport.pending().is_empty());
        assert_eq!(w.transport.0.cursor(), (0, 0, None));
        let log = p.history();
        let d = call_budget(&log);
        let i = log
            .iter()
            .position(|e| matches!(e,Event::Poll(ms,0) if *ms>0))
            .unwrap();
        let blocked = Event::Drain(Drain::Live, Err(io::ErrorKind::WouldBlock));
        assert!(log[..i].ends_with(&[
            Event::Receive(d),
            Event::Live,
            Event::Read(8192, Err(libc::EAGAIN)),
            blocked.clone(),
            Event::Time(d, false),
            Event::Entry(true),
            Event::Wait(WaitStage::Status, p.pid(), false, Ok(None))
        ]));
        let mut events = vec![
            Event::Live,
            Event::Live,
            blocked,
            Event::Time(d, false),
            Event::Read(8192, Ok(split)),
            Event::Retain(wire[..split].to_vec(), 0, 0),
            Event::Live,
            Event::Exited,
            Event::Drain(Drain::Live, Ok(0)),
            Event::Time(d, false),
        ];
        let len = wire.len() - 4;
        if split == 6 {
            events.extend([Event::Header(len), Event::Growth(len, 2, 0)]);
        }
        let (header, body) = (split.min(4), split.saturating_sub(4));
        events.extend([
            Event::Parsed(header, body),
            Event::Read(8192, Ok(wire.len() - split)),
            Event::Retain(wire[split..].to_vec(), header, body),
            Event::Drain(Drain::Live, Ok(0)),
            Event::Time(d, false),
        ]);
        if split == 2 {
            events.push(Event::Header(len));
        }
        let mut actual = log[i + 1..].to_vec();
        if let Some(Event::Growth(size, n, cap)) = actual.get(events.len()) {
            assert_eq!((*size, *n), (len, len - body));
            assert!(*cap < len);
            actual.remove(events.len());
        }
        events.extend([
            Event::Parsed(4, len),
            Event::Decode(wire[4..].to_vec()),
            Event::Dispatch,
            Event::Returned,
        ]);
        assert_eq!(actual, events);
        drop(w);
        p.reaped();
        // An empty group can return ESRCH after its sole member exits.
        let after = p.history();
        let Event::Signal(_, _, _, result) = after[log.len() + 2] else {
            panic!("missing final group decision")
        };
        assert!(result.is_ok() || result == Err(libc::ESRCH));
        assert_eq!(
            &after[log.len()..],
            &[
                Event::Entry(false),
                Event::Wait(
                    WaitStage::RetirementEntry,
                    p.pid(),
                    false,
                    Ok(Some(NativeExit::Exited(23)))
                ),
                Event::Signal(SignalStep::FinalGroup, -p.pid(), libc::SIGKILL, result),
                Event::Consume(p.pid(), libc::WNOHANG, 23 << 8),
                Event::Reaped(23 << 8)
            ]
        );
        let ops = operations(&p);
        h.interrupt();
        drop(h);
        assert_eq!(operations(&p), ops);
        assert!(p.destroyed.load(SeqCst));
    }
}

#[test]
fn prefixed_result_requires_immediate_valid_reference_on_original_deadline() {
    let prefix = legacy_frame(r#"{"Prefix":{"Ok":{"Rld0":"small"}}}"#);
    let end = legacy_frame(r#"{"Finished":{"result":"Prefixed","output":"","logs":""}}"#);
    for bytes in [
        end.clone(),
        [prefix.clone(), end.clone()].concat(), // redundant, including buffered read-ahead
        [prefix.clone(), text("ordinary")].concat(),
        [prefix.clone(), prefix.clone()].concat(),
        legacy_frame(r#"{"Prefix":{"Ok":"Unit"}}"#),
        legacy_frame(r#"{"Prefix":{"Ok":"Ready"}}"#),
        legacy_frame(r#"{"Prefix":{"Ok":{"Lifecycle":{"render_requested":true,"loaded":false}}}}"#),
        legacy_frame(r#"{"Prefix":{"Ok":{"Value":null}}}"#),
        legacy_frame(r#"{"Prefix":"EvalLimit"}"#),
        legacy_frame(r#"{"Finished":{"result":"EvalLimit","output":"","logs":""}}"#),
        legacy_frame(r#"{"Finished":{"result":{"Ok":"Unit"},"output":"","logs":""}}"#),
        legacy_frame(
            r#"{"Finished":{"result":{"Ok":{"Rld0":"ok"}},"output":"","logs":{"raw":"","written":0,"keep":1,"suffix":"Unchanged"}}}"#,
        ),
        legacy_frame(
            r#"{"Finished":{"result":{"Ok":{"Rld0":"ok"}},"output":{"$yinz-bytes":"/w=="},"logs":""}}"#,
        ),
    ] {
        let (p, mut w, h) = fixture(Fault::None, Gate::Prefix(bytes, vec![], false));
        assert!(w.render(1, 1).is_err());
        fatal(&p, w, h);
    }
    for terminal in [
        legacy_frame(r#"{"HostCall":"never"}"#),
        legacy_frame(r#"{"SourceRequest":{"origin":"x","specifier":"y"}}"#),
        legacy_frame(r#"{"ResolverRequest":null}"#),
        legacy_frame(r#"{"Finished":{"result":"Prefixed","output":""}}"#),
        legacy_frame(r#"{"Finished":{"result":"Prefixed","output":"","logs":""}}x"#),
        end.clone(),
    ] {
        let expire = terminal == end;
        let (p, mut w, h) = fixture(Fault::None, Gate::Prefix(prefix.clone(), terminal, expire));
        let error = w.render(1, 1).unwrap_err();
        let log = p.history();
        let d = call_budget(&log);
        assert_eq!(
            log.iter()
                .filter(|event| **event == Event::Receive(d))
                .count(),
            2
        );
        assert!(!log.contains(&Event::Callback));
        if expire {
            assert_eq!(
                error.to_string(),
                "Steel worker exceeded 30 second deadline"
            );
        }
        fatal(&p, w, h);
    }
}

#[test]
fn incomplete_prefix_never_publishes_a_result() {
    let prefix = legacy_frame(r#"{"Prefix":{"Err":"incomplete"}}"#);
    let terminal = legacy_frame(r#"{"Finished":{"result":"Prefixed","output":"","logs":""}}"#);
    for n in [0, 2, 6] {
        idle([prefix.as_slice(), &terminal[..n]].concat(), None);
    }
    let (p, mut w, h) = fixture(Fault::None, Gate::Quiet);
    w.probe.as_mut().unwrap().watch.as_mut().unwrap().gate =
        Gate::PrefixInterrupt(w.interruption_handle());
    assert!(w.render(1, 1).is_err());
    fatal(&p, w, h);
}
