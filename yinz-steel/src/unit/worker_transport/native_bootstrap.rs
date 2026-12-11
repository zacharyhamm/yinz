//! Private pre-exec protocol. No Child exists in user code until std returns.
//! The diagnostic stream never grants permission. Every transition has a
//! separate gate, and each permission pipe is drained to EOF exactly once.
use super::*;
use native_fixture::{pipe, transfer};
use native_startup::{Kind::*, Run};
use native_wait::clock;
use std::{fs::File, os::fd::RawFd};

type Frame = [u64; 8];
const SIZE: usize = size_of::<Frame>();
const PREFIX: usize = SIZE - 1;
const HELLO: u64 = 1;
const WITNESS: u64 = 2;
const PARK: u64 = 3;
const READ: u64 = 4;
const ACCEPT: u64 = 5;
const DENY: u64 = 6;
const LEADER: u64 = 7;
const EXEC: u64 = 8;
const GRANT: u64 = 9;
const PUBLISH: u64 = 10;
const EXPIRED: u64 = 11;

#[derive(Clone, Copy)]
struct Identity {
    nonce: u64,
    pid: i32,
    parent: i32,
    group: i32,
    until: u64,
}
impl Identity {
    fn frame(self, stage: u64, tag: u64, value: u64) -> Frame {
        [
            self.nonce,
            self.pid as u64,
            self.parent as u64,
            self.group as u64,
            self.until,
            stage,
            tag,
            value,
        ]
    }
    fn valid(self, parent: i32, group: i32, live: bool) -> bool {
        self.pid > 1
            && self.parent > 1
            && self.pid != parent
            && parent == self.parent
            && group > 0
            && group == self.group
            && self.nonce != 0
            && live
    }
}

fn send(fd: RawFd, frame: &Frame, size: usize) -> isize {
    // All callers pass SIZE or PREFIX. Both fit in the minimum PIPE_BUF.
    if size > SIZE {
        return -1;
    }
    unsafe { libc::write(fd, frame.as_ptr().cast(), size) }
}

#[derive(Default, Debug)]
pub(super) struct Policy {
    pub cancelled: bool,
    next: u64,
    decisions: [Option<Issue>; 2],
}
#[derive(Clone, Copy, Debug)]
struct Issue {
    start: u64,
    end: u64,
    bytes: isize,
    committed: bool,
}

impl Policy {
    // Cancellation uses the same Watched lock. A complete atomic write
    // commits this grant, even if the child has yet to run. Retire the slot
    // on every attempt, including denial, failed writes and prefixes.
    fn issue(
        &mut self,
        stage: usize,
        expected: &Frame,
        frame: &Frame,
        fd: RawFd,
        size: usize,
    ) -> Issue {
        let slot = &mut self.decisions[stage - 1];
        let eligible = slot.is_none()
            && self.next + 1 == stage as u64
            && !self.cancelled
            && frame == expected
            && matches!(size, SIZE | PREFIX);
        let start = clock();
        let bytes = if eligible && start < expected[4] {
            send(fd, frame, size)
        } else {
            0
        };
        let committed = bytes == SIZE as isize;
        let issue = Issue {
            start,
            end: clock(),
            bytes,
            committed,
        };
        if slot.is_none() {
            *slot = Some(issue);
        }
        if committed {
            self.next = stage as u64;
        }
        issue
    }
}

// The receiver uses its own clock, identity and one-shot stage cursor.
// EOF is required even for a full grant. HUP does not discard queued data.
fn decide(expected: &Frame, actual: &Frame, bytes: usize, next: &mut u64, at: u64) -> i32 {
    if at >= expected[4] {
        return libc::ETIMEDOUT;
    }
    if bytes == 0 {
        return libc::ECANCELED;
    }
    if bytes != SIZE || expected != actual || *next != actual[5] {
        return libc::EPROTO;
    }
    *next = next.saturating_add(1);
    0
}

struct Pair {
    read: File,
    write: File,
}
impl Pair {
    fn new() -> Self {
        let (read, write) = pipe();
        for f in [&read, &write] {
            assert!(f.as_raw_fd() > 2);
            assert_eq!(
                unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GETFD) },
                libc::FD_CLOEXEC
            );
        }
        Self { read, write }
    }
}

pub(super) struct Pipes {
    diag: Pair,
    publication: Pair,
    witness: Pair,
    gates: Pair,
    grants: [Pair; 2],
    finish: Pair,
}
#[derive(Clone)]
pub(super) struct Controller {
    diag: Arc<File>,
    publication: Arc<File>,
    witness: Option<Arc<File>>,
    gates: Arc<File>,
    grants: [Option<Arc<File>>; 2],
}

// Numeric copies are taken while all descriptors are reserved. Child-written
// pipes retain their CLOEXEC readers in the child until exec or _exit, so
// even a vanished observer cannot produce SIGPIPE. At most 12 small records
// go to diag, two to publication and one to witness.
impl Pipes {
    pub fn prepare(run: &Run, command: &mut Command) -> (Controller, Arc<File>, Vec<File>) {
        let Self {
            diag,
            publication,
            witness,
            gates,
            grants: [one, two],
            finish,
        } = Self {
            diag: Pair::new(),
            publication: Pair::new(),
            witness: Pair::new(),
            gates: Pair::new(),
            grants: [Pair::new(), Pair::new()],
            finish: Pair::new(),
        };
        let raw = ChildSide {
            diag: diag.write.as_raw_fd(),
            publication: publication.write.as_raw_fd(),
            witness: witness.write.as_raw_fd(),
            gates: gates.read.as_raw_fd(),
            first: one.read.as_raw_fd(),
            second: two.read.as_raw_fd(),
            finish: finish.read.as_raw_fd(),
            writers: [
                gates.write.as_raw_fd(),
                one.write.as_raw_fd(),
                two.write.as_raw_fd(),
                finish.write.as_raw_fd(),
            ],
            until: run.pre(),
            late: run.at(15),
            nonce: run.nonce,
            short: match run.kind {
                ShortPublication => 1,
                ShortAck => 2,
                _ => 0,
            },
            held: run.kind == LateChild,
        };
        // SAFETY: ChildSide is plain data. Only async-signal-safe operations
        // and stack locals from here until std execs or writes its errno.
        unsafe {
            command.pre_exec(move || raw.launch().map_err(io::Error::from_raw_os_error));
        }
        let controller = Controller {
            diag: Arc::new(diag.read),
            publication: Arc::new(publication.read),
            witness: Some(Arc::new(witness.read)),
            gates: Arc::new(gates.write),
            grants: [Some(Arc::new(one.write)), Some(Arc::new(two.write))],
        };
        let completion = Arc::new(finish.write);
        // A timeout can retire both helpers before fork. Keep the original
        // numbers (dup would not suffice) until HELLO or launch teardown.
        run.state.lock().reserved = Some((controller.clone(), completion.clone()));
        (
            controller,
            completion,
            vec![
                diag.write,
                publication.write,
                witness.write,
                gates.read,
                one.read,
                two.read,
                finish.read,
            ],
        )
    }
}

struct ChildSide {
    diag: RawFd,
    publication: RawFd,
    witness: RawFd,
    gates: RawFd,
    first: RawFd,
    second: RawFd,
    finish: RawFd,
    writers: [RawFd; 4],
    until: u64,
    late: u64,
    nonce: u64,
    short: u64,
    held: bool,
}

fn timely(until: u64) -> Result<(), i32> {
    if clock() < until {
        Ok(())
    } else {
        Err(libc::ETIMEDOUT)
    }
}
fn ready(fd: RawFd, until: u64) -> Result<(), i32> {
    let mut p = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        timely(until)?;
        let result = unsafe { libc::poll(&mut p, 1, 10) };
        if result < 0 {
            return Err(libc::EIO);
        }
        if result > 0 {
            return timely(until);
        }
    }
}
fn gate(fd: RawFd, byte: u8, until: u64) -> Result<(), i32> {
    ready(fd, until)?;
    let mut got = 0u8;
    if unsafe { libc::read(fd, (&raw mut got).cast(), 1) } != 1 || got != byte {
        return Err(libc::ECANCELED);
    }
    timely(until)
}
fn drain(fd: RawFd, frame: &mut Frame, until: u64) -> Result<usize, i32> {
    let mut count = 0usize;
    loop {
        ready(fd, until)?;
        let mut extra = 0u8;
        let n = if count == SIZE {
            unsafe { libc::read(fd, (&raw mut extra).cast(), 1) }
        } else {
            // count is advanced only by the bounded read below.
            unsafe {
                libc::read(
                    fd,
                    frame.as_mut_ptr().cast::<u8>().add(count).cast(),
                    SIZE.saturating_sub(count),
                )
            }
        };
        if n < 0 {
            return Err(libc::EIO);
        }
        if n == 0 {
            return Ok(count);
        }
        if count == SIZE {
            return Err(libc::EPROTO);
        }
        count = count.saturating_add(n as usize);
    }
}

impl ChildSide {
    fn record(&self, frame: Frame) -> Result<(), i32> {
        if send(self.diag, &frame, SIZE) == SIZE as isize {
            Ok(())
        } else {
            Err(libc::EIO)
        }
    }
    fn grant(&self, id: Identity, stage: u64, fd: RawFd, next: &mut u64) -> Result<(), i32> {
        let len = if self.short == stage { PREFIX } else { SIZE };
        timely(self.until)?;
        if send(self.publication, &id.frame(stage, PUBLISH, 0), len) != len as isize {
            return Err(libc::EIO);
        }
        self.record(id.frame(stage, PARK, len as u64))?;
        gate(self.gates, stage as u8, self.until)?;
        self.record(id.frame(stage, READ, clock()))?;
        let mut actual = [0; 8];
        let result = drain(fd, &mut actual, self.until);
        let bytes = match result {
            Err(libc::ETIMEDOUT) => {
                self.record(id.frame(stage, EXPIRED, clock()))?;
                return Err(libc::ETIMEDOUT);
            },
            other => other?,
        };
        let error = decide(&id.frame(stage, GRANT, 0), &actual, bytes, next, clock());
        self.record(id.frame(stage, if error == 0 { ACCEPT } else { DENY }, bytes as u64))?;
        if error != 0 {
            return Err(error);
        }
        self.record(actual)?;
        timely(self.until)
    }
    fn launch(&self) -> Result<(), i32> {
        for fd in self.writers {
            if unsafe { libc::close(fd) } != 0 {
                return Err(libc::EIO);
            }
        }
        let mut id = Identity {
            nonce: self.nonce,
            pid: unsafe { libc::getpid() },
            parent: unsafe { libc::getppid() },
            group: unsafe { libc::getpgrp() },
            until: self.until,
        };
        self.record(id.frame(0, HELLO, clock()))?;
        if let Err(e) = gate(self.gates, 0, self.until) {
            if e == libc::ETIMEDOUT {
                self.record(id.frame(0, EXPIRED, clock()))?;
            }
            return Err(e);
        }
        let receipt = id.frame(0, WITNESS, SIZE as u64);
        if send(self.witness, &receipt, SIZE) != SIZE as isize {
            return Err(libc::EIO);
        }
        self.record(receipt)?;
        let mut next = 1;
        self.grant(id, 1, self.first, &mut next)?;
        timely(self.until)?;
        if unsafe { libc::setpgid(0, 0) } != 0 {
            return Err(libc::EPERM);
        }
        id.group = unsafe { libc::getpgrp() };
        self.record(id.frame(1, LEADER, clock()))?;
        gate(self.gates, 3, self.until)?;
        self.grant(id, 2, self.second, &mut next)?;
        self.record(id.frame(2, EXEC, clock()))?;
        if self.held {
            gate(self.finish, 4, self.late)
        } else {
            timely(self.until)
        }
    }
}

fn receive(file: &File, end: u64) -> Frame {
    let mut data = [[0; 8]; 8];
    assert!(
        transfer(file, data.as_flattened_mut(), false, end),
        "bootstrap receipt"
    );
    data.map(u64::from_ne_bytes)
}
fn publication(mut file: &File, expected: Frame) -> usize {
    // PARK brackets the write. No next publication can start while gated.
    let bytes = expected.map(u64::to_ne_bytes);
    let mut actual = [0; SIZE + 1];
    let mut count = 0;
    loop {
        match file.read(&mut actual[count..]) {
            Ok(0) => panic!("early publication EOF"),
            Ok(n) => count += n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => panic!("publication: {e}"),
        }
    }
    assert_eq!(&actual[..count], &bytes.as_flattened()[..count]);
    count
}

#[derive(Debug)]
pub(super) struct Receipt {
    id: Frame,
    decoded: Option<Frame>,
    action: Option<u64>,
    read: u64,
    bytes: usize,
    accepted: bool,
    expired: bool,
}
impl Controller {
    pub fn drive(&mut self, run: &Run) {
        let end = run.pre();
        let hello = receive(&self.diag, end);
        let pid = i32::try_from(hello[1]).unwrap();
        let mut id = Identity {
            nonce: run.nonce,
            pid,
            parent: run.parent,
            group: run.group,
            until: end,
        };
        assert_eq!(hello, id.frame(0, HELLO, hello[7]));
        assert!(hello[7] >= run.origin && hello[7] < end && pid != run.group);
        assert!(id.valid(
            unsafe { libc::getpid() },
            unsafe { libc::getpgrp() },
            native_wait::direct(pid)
        ));
        run.pending(pid, run.group);
        // The child has closed its inherited writers. Restore sole ownership
        // before closing the witness or publishing any grant.
        run.release_reservations();
        run.state.lock().pid = pid;
        run.mark("pending");
        let mut receipts = Vec::new();
        if run.kind == Pending {
            let msg = receive(&self.diag, run.at(10));
            assert_eq!(msg, id.frame(0, EXPIRED, msg[7]));
            assert!(msg[7] >= end && msg[7] <= clock());
            run.mark("expired");
        } else {
            let witness = self.witness.take().filter(|_| run.kind != WitnessClosed);
            if witness.is_none() {
                run.mark("reader_closed");
            }
            assert!(transfer(&self.gates, &mut [0], true, end));
            let written = receive(&self.diag, end);
            assert_eq!(written, id.frame(0, WITNESS, SIZE as u64));
            if let Some(reader) = witness {
                assert_eq!(receive(&reader, end), written);
            }
            run.mark("witness64");
            for stage in 1..=2 {
                let first = stage == 1;
                let park = receive(&self.diag, end);
                let expected = id.frame(stage, PUBLISH, 0);
                let n = publication(&self.publication, expected);
                assert_eq!(park, id.frame(stage, PARK, n as u64));
                let short = matches!((run.kind, stage), (ShortPublication, 1) | (ShortAck, 2));
                assert_eq!(n, if short { PREFIX } else { SIZE });
                run.pending(pid, id.group);
                run.mark(match (first, short) {
                    (true, true) => "publication63",
                    (true, false) => "publication64",
                    (false, true) => "ack63",
                    (false, false) => "ack64",
                });
                run.mark(if first { "park1" } else { "park2" });
                let withheld = stage == 2 && run.kind == Refused;
                let grant = id.frame(stage, GRANT, 0);
                if !withheld {
                    if short || matches!((run.kind, stage), (Revoked, 1) | (ExecRevoked, 2)) {
                        run.cancel();
                    }
                    let writer = self.grants[stage as usize - 1].as_ref().unwrap();
                    let prefix = matches!(
                        (run.kind, stage),
                        (ShortPromotionGrant, 1) | (ShortExecGrant, 2)
                    );
                    let issue = run.state.lock().policy.issue(
                        stage as usize,
                        &grant,
                        &grant,
                        writer.as_raw_fd(),
                        if prefix { PREFIX } else { SIZE },
                    );
                    assert!(issue.end < end && issue.bytes >= 0);
                    run.mark(if first { "issue1" } else { "issue2" });
                    if matches!((run.kind, stage), (PromotionQueued, 1) | (ExecQueued, 2)) {
                        run.cancel();
                    }
                    drop(self.grants[stage as usize - 1].take());
                    run.mark(if first { "close1" } else { "close2" });
                } else {
                    run.mark("withheld");
                }
                run.mark(if first { "release1" } else { "release2" });
                assert!(transfer(&self.gates, &mut [stage as u8], true, end));
                let read = receive(&self.diag, end);
                assert_eq!(read, id.frame(stage, READ, read[7]));
                assert!(read[7] < end);
                run.mark(if first { "read1" } else { "read2" });
                let msg = receive(&self.diag, run.at(10));
                if withheld {
                    assert_eq!(msg, id.frame(stage, EXPIRED, msg[7]));
                    assert!(msg[7] >= end && msg[7] <= clock());
                    run.mark("expired");
                } else {
                    assert!(matches!(msg[6], ACCEPT | DENY));
                    assert_eq!(msg, id.frame(stage, msg[6], msg[7]));
                    run.mark(if first { "decision1" } else { "decision2" });
                }
                receipts.push(Receipt {
                    id: grant,
                    decoded: None,
                    action: None,
                    read: read[7],
                    bytes: if withheld { 0 } else { msg[7] as usize },
                    accepted: msg[6] == ACCEPT,
                    expired: withheld,
                });
                if msg[6] != ACCEPT {
                    break;
                }
                let receipt = receipts.last_mut().unwrap();
                receipt.decoded = Some(receive(&self.diag, end));
                let action = receive(&self.diag, end);
                receipt.action = Some(action[7]);
                assert!(action[7] >= read[7] && action[7] < end);
                if first {
                    id.group = pid;
                    assert_eq!(action, id.frame(1, LEADER, action[7]));
                    run.pending(pid, pid);
                    assert!(native_wait::live(pid));
                    run.mark("leader");
                    assert!(transfer(&self.gates, &mut [3], true, end));
                } else {
                    assert_eq!(action, id.frame(2, EXEC, action[7]));
                    if run.kind == LateChild {
                        run.pending(pid, pid);
                    }
                    run.mark("exec");
                }
            }
        }
        run.state.lock().receipts = Some((receipts, self.diag.clone(), self.publication.clone()));
    }
}

// Only the synchronous launch owner credits the comparison. It still has
// the immutable issuance record after the controller has sent and exited.
pub(super) fn compare(run: &Run, pid: i32) {
    run.wait("bootstrap transcript", run.at(15), |s| s.receipts.is_some());
    let (receipts, diag, pub_rx) = run.state.lock().receipts.take().unwrap();
    native_fixture::await_eof(&diag, run.at(15));
    native_fixture::await_eof(&pub_rx, run.at(15));
    let decisions = run.state.lock().policy.decisions;
    let mut grants = Vec::new();
    for (i, r) in receipts.iter().enumerate() {
        let issue = decisions[i];
        assert_eq!(r.id[1], pid as u64);
        assert_eq!(r.id[5], i as u64 + 1);
        let (start, end, n, committed) = if let Some(d) = issue {
            assert!(!r.expired && d.end <= r.read);
            assert_eq!(d.bytes, r.bytes as isize);
            assert_eq!(d.committed, r.accepted);
            (
                d.start - run.origin,
                d.end - run.origin,
                d.bytes,
                d.committed,
            )
        } else {
            assert!(r.expired && !r.accepted);
            (0, 0, 0, false)
        };
        assert_eq!(r.decoded, r.accepted.then_some(r.id));
        grants.push(json!({"frame":r.id,"decoded":r.decoded,"action":r.action.map(|at|at-run.origin),"write":[start,end,n,committed],
            "read":[r.read-run.origin,r.bytes,r.accepted,!r.expired]}));
    }
    assert!(decisions[receipts.len()..].iter().all(Option::is_none));
    run.state.lock().grants = grants;
    run.mark("compared");
}

// Exercise both orders without forking, closing raw descriptors or relying
// on the allocator to reuse a particular number.
pub(super) fn reservation_control(run: &Run, started: bool) {
    let mut command = Command::new("/usr/bin/true");
    let (driver, finish, _held) = Pipes::prepare(run, &mut command);
    let original = [
        &driver.diag,
        &driver.publication,
        driver.witness.as_ref().unwrap(),
        &driver.gates,
        driver.grants[0].as_ref().unwrap(),
        driver.grants[1].as_ref().unwrap(),
        &finish,
    ]
    .map(Arc::downgrade);
    if started {
        assert!(run.begin_spawn());
    }
    run.cancel();
    drop((driver, finish));
    if !started {
        assert!(!run.begin_spawn());
    }
    assert!(original.iter().all(|fd| fd.upgrade().is_some()));
    run.release_reservations();
    assert!(original.iter().all(|fd| fd.upgrade().is_none()));
}

pub(super) fn controls() {
    let id = Identity {
        nonce: 1,
        pid: 42,
        parent: 21,
        group: 4,
        until: clock() + 10_000_000_000,
    };
    assert!(id.valid(21, 4, true));
    for bad in [
        Identity { pid: 0, ..id },
        Identity { pid: -1, ..id },
        Identity { pid: 1, ..id },
        Identity { parent: 0, ..id },
        Identity { parent: 22, ..id },
        Identity { group: 5, ..id },
        Identity { nonce: 0, ..id },
    ] {
        assert!(!bad.valid(21, 4, true));
    }
    assert!(!id.valid(21, 4, false));
    for stage in [1, 2] {
        let grant = id.frame(stage, GRANT, 0);
        let fresh = || Policy {
            next: stage - 1,
            ..Policy::default()
        };
        let (rx, tx) = pipe();
        let issue = |p: &mut Policy, frame: &Frame, n| {
            p.issue(stage as usize, &grant, frame, tx.as_raw_fd(), n)
        };
        let mut policy = fresh();
        assert!(issue(&mut policy, &grant, SIZE).committed);
        policy.cancelled = true;
        assert!(policy.decisions[stage as usize - 1].unwrap().committed);
        let got = receive(&rx, id.until);
        let mut next = stage;
        let mut cursor = stage;
        assert_eq!(decide(&grant, &got, SIZE, &mut next, clock()), 0);
        assert_ne!(decide(&grant, &got, SIZE, &mut next, clock()), 0);
        policy.cancelled = false;
        assert_eq!(issue(&mut policy, &grant, SIZE).bytes, 0);
        let mut cancelled = fresh();
        cancelled.cancelled = true;
        assert_eq!(issue(&mut cancelled, &grant, SIZE).bytes, 0);
        assert_eq!(
            decide(&grant, &[0; 8], 0, &mut cursor, clock()),
            libc::ECANCELED
        );
        let mut partial = fresh();
        assert_eq!(issue(&mut partial, &grant, PREFIX).bytes, PREFIX as isize);
        assert_eq!(issue(&mut partial, &grant, SIZE).bytes, 0);
        assert_eq!(
            decide(&grant, &got, PREFIX, &mut cursor, clock()),
            libc::EPROTO
        );
        let expired = Identity { until: 1, ..id }.frame(stage, GRANT, 0);
        assert_eq!(
            fresh()
                .issue(stage as usize, &expired, &expired, tx.as_raw_fd(), SIZE)
                .bytes,
            0
        );
        assert_eq!(
            decide(&expired, &expired, SIZE, &mut cursor, clock()),
            libc::ETIMEDOUT
        );
        for i in 0..8 {
            let mut stale = grant;
            stale[i] ^= 1;
            assert_eq!(issue(&mut fresh(), &stale, SIZE).bytes, 0);
            assert_eq!(
                decide(&grant, &stale, SIZE, &mut cursor, clock()),
                libc::EPROTO
            );
        }
    }
}
