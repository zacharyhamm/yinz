//! One launch, one consuming owner. The observer never borrows the Child.
use super::*;
use native_bootstrap as bootstrap;
use native_fixture::{self as fixture, transfer, Pin};
use native_scope::{now, remaining, Inputs};
use std::{
    fs::File,
    os::fd::FromRawFd,
    panic::{catch_unwind, resume_unwind, AssertUnwindSafe},
    sync::mpsc,
    thread::{self, JoinHandle},
};
use yinz_test_support::Watched;
use Kind::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub(super) enum Kind {
    Pending,
    Revoked,
    ExecRevoked,
    PromotionQueued,
    ExecQueued,
    Refused,
    ShortPublication,
    ShortAck,
    ShortPromotionGrant,
    ShortExecGrant,
    ExecEnoent,
    WitnessClosed,
    BeforeReady,
    Unpublished,
    ReportStop,
    ReportUnwind,
    LateChild,
}

const CASES: &[(Kind, &str)] = &[
    (Pending, "worker::client::tests::worker_startup_pending"),
    (Revoked, "worker::client::tests::worker_startup_revoked"),
    (
        ExecRevoked,
        "worker::client::tests::worker_startup_exec_revoked",
    ),
    (
        PromotionQueued,
        "worker::client::tests::worker_startup_promotion_queued",
    ),
    (
        ExecQueued,
        "worker::client::tests::worker_startup_exec_queued",
    ),
    (Refused, "worker::client::tests::worker_startup_refused"),
    (
        ShortPublication,
        "worker::client::tests::worker_startup_short_publication",
    ),
    (ShortAck, "worker::client::tests::worker_startup_short_ack"),
    (
        ShortPromotionGrant,
        "worker::client::tests::worker_startup_short_promotion_grant",
    ),
    (
        ShortExecGrant,
        "worker::client::tests::worker_startup_short_exec_grant",
    ),
    (
        ExecEnoent,
        "worker::client::tests::worker_startup_exec_enoent",
    ),
    (
        WitnessClosed,
        "worker::client::tests::worker_startup_witness_closed",
    ),
    (
        BeforeReady,
        "worker::client::tests::worker_startup_before_ready",
    ),
    (
        Unpublished,
        "worker::client::tests::worker_startup_unpublished",
    ),
    (
        ReportStop,
        "worker::client::tests::worker_startup_report_stop",
    ),
    (
        ReportUnwind,
        "worker::client::tests::worker_startup_report_unwind",
    ),
    (
        LateChild,
        "worker::client::tests::worker_startup_late_child",
    ),
];

const SECOND: u64 = 1_000_000_000;
const PRIVATE: &str = "YINZ_STEEL_STARTUP_FDS";
const ENTRY: &str = "worker::client::tests::native_startup::startup_worker";

impl Kind {
    pub fn name(self) -> &'static str {
        CASES[self as usize].1
    }
    fn absent(self) -> bool {
        matches!(self, ExecEnoent | WitnessClosed | ReportStop)
    }
    fn child(self) -> bool {
        matches!(
            self,
            BeforeReady | Unpublished | LateChild | ReportUnwind | ExecQueued
        )
    }
    fn early_report(self) -> bool {
        matches!(self, LateChild | ReportUnwind)
    }
    fn error(self) -> i32 {
        match self {
            Pending | Refused => libc::ETIMEDOUT,
            ShortPromotionGrant | ShortExecGrant => libc::EPROTO,
            ExecEnoent | WitnessClosed | ReportStop => libc::ENOENT,
            _ => libc::ECANCELED,
        }
    }
}

pub(super) fn entry_controls(good: &Inputs) {
    use native_scope::{enter, Case};
    for &(kind, name) in CASES {
        let mut input = good.clone();
        input.args[1] = name.into();
        let run = &input.vars["NEXTEST_RUN_ID"];
        input.vars.insert(
            "NEXTEST_ATTEMPT_ID".into(),
            format!("{run}:yinz-steel${name}"),
        );
        input.vars.insert("NEXTEST_TEST_NAME".into(), name.into());
        input
            .vars
            .insert("YINZ_STEEL_TIMED_CASE".into(), name.into());
        input.vars.insert("NEXTEST_TEST_THREADS".into(), "1".into());
        let mut count = 0;
        let mut attempt = |i: &Inputs| enter(i, Case::Startup(kind), name, Some(&mut count));
        attempt(&input).unwrap();
        for (k, v) in [
            ("NEXTEST_RUN_ID", "00000000-0000-0000-0000-000000000000"),
            ("NEXTEST_TEST_NAME", "wrong"),
            ("NEXTEST_TEST_GROUP_SLOT", "1"),
            ("NEXTEST_ATTEMPT", "2"),
            ("NEXTEST_TOTAL_ATTEMPTS", "2"),
            ("NEXTEST_TEST_GROUP", "@global"),
            ("NEXTEST_EXECUTION_MODE", "shared"),
            ("YINZ_STEEL_CONFIG", ""),
            ("YINZ_TEST_WORKER_GENERATION", ""),
            ("NEXTEST_TEST_THREADS", "2"),
            ("YINZ_STEEL_UNIT", "fallback"),
            ("YINZ_STEEL_TIMED_CASE", "wrong"),
        ] {
            let mut bad = input.clone();
            bad.vars.insert(k.into(), v.into());
            assert!(attempt(&bad).is_err(), "{k}");
        }
        let mut bad = input.clone();
        bad.image[0] ^= 1;
        assert!(attempt(&bad).is_err());
        bad = input.clone();
        bad.args.clear();
        assert!(attempt(&bad).is_err());
        bad.vars.clear();
        assert!(attempt(&bad).is_err());
        input.vars.remove("YINZ_STEEL_TIMED_CASE");
        input.vars.insert("NEXTEST_TEST_THREADS".into(), "2".into());
        attempt(&input).unwrap();
        assert_eq!(count, 2);
    }
}

type Failure = Box<dyn std::any::Any + Send>;

#[derive(Default)]
pub(super) struct State {
    pub policy: bootstrap::Policy,
    pub pid: i32,
    pub reserved: Option<(bootstrap::Controller, Arc<File>)>,
    pub receipts: Option<(Vec<bootstrap::Receipt>, Arc<File>, Arc<File>)>,
    pub grants: Vec<Value>,
    events: Vec<(&'static str, u64)>,
    failure: Option<Failure>,
    secondary: Vec<Failure>,
    abort: bool,
    evaluator: bool,
    handoff: bool,
    sent: Option<u64>,
    delivered: Option<u64>,
    consumed: bool,
    launch_end: u64,
    owner_thread: String,
    wait: Value,
    challenge: Value,
    result: Option<&'static str>,
}

impl State {
    fn has(&self, key: &str) -> bool {
        self.events.iter().any(|(name, _)| *name == key)
    }
    fn release(&mut self, evaluator: bool) -> bool {
        let slot = if evaluator {
            &mut self.evaluator
        } else {
            &mut self.handoff
        };
        if *slot || self.policy.cancelled || self.abort || self.sent.is_some() {
            return false;
        }
        *slot = true;
        true
    }
}

#[derive(Clone)]
pub(super) struct Run {
    pub origin: u64,
    pub kind: Kind,
    pub nonce: u64,
    pub group: i32,
    pub parent: i32,
    pub state: Watched<State>,
    pin: Arc<Pin>,
    token: Arc<u64>,
    observer: Arc<u64>,
}
impl Run {
    fn new(origin: u64, kind: Kind, pin: Arc<Pin>) -> Self {
        Self {
            origin,
            kind,
            nonce: rand::random(),
            group: unsafe { libc::getpgrp() },
            parent: unsafe { libc::getpid() },
            state: Watched::default(),
            pin,
            token: Arc::new(rand::random()),
            observer: Arc::new(rand::random()),
        }
    }
    pub(super) fn begin_spawn(&self) -> bool {
        let thread = format!("{:?}", thread::current().id());
        let mut state = self.state.lock();
        let at = now();
        if state.policy.cancelled || at >= self.pre() || state.reserved.is_none() {
            return false;
        }
        state.owner_thread = thread;
        state.events.push(("spawn", at - self.origin));
        true
    }
    pub fn release_reservations(&self) {
        let reserved = self.state.lock().reserved.take();
        drop(reserved);
    }
    pub fn at(&self, seconds: u64) -> u64 {
        self.origin + seconds * SECOND
    }
    pub fn pre(&self) -> u64 {
        self.at(if matches!(self.kind, Pending | Refused) {
            6
        } else {
            10
        })
    }
    fn cutoff(&self) -> u64 {
        self.at(if self.kind == BeforeReady { 45 } else { 20 })
    }
    fn cleanup(&self) -> u64 {
        self.at(if self.kind == BeforeReady { 48 } else { 25 })
    }
    fn result_limit(&self) -> u64 {
        self.at(if self.kind == BeforeReady { 42 } else { 15 })
    }
    pub fn mark(&self, key: &'static str) {
        self.state.lock().events.push((key, now() - self.origin));
    }
    pub fn wait(&self, key: &str, end: u64, ready: impl Fn(&State) -> bool) {
        let ok = self.state.wait_until(key, remaining(end), |s| {
            if ready(s) {
                Some(true)
            } else if s.failure.is_some() {
                Some(false)
            } else {
                None
            }
        });
        assert!(ok && now() <= end, "failed or late {key}");
    }
    fn event(&self, key: &str, end: u64) {
        self.wait(key, end, |s| s.has(key));
    }
    pub fn pending(&self, pid: i32, group: i32) {
        assert!(pid > 1 && pid != self.parent && pid != self.group && group > 0);
        assert_eq!(unsafe { libc::getpgid(pid) }, group);
        assert!(native_wait::direct(pid));
        assert_eq!(self.state.lock().launch_end, 0);
        assert!(now() < self.pre());
    }
    pub fn cancel(&self) {
        let mut s = self.state.lock();
        if !s.policy.cancelled {
            s.policy.cancelled = true;
            s.events.push(("cancel", now() - self.origin));
        }
    }
    fn fail(&self, payload: Failure) {
        let mut s = self.state.lock();
        if s.failure.is_none() {
            s.policy.cancelled = true;
            s.failure = Some(payload)
        } else {
            s.secondary.push(payload);
        }
    }
    fn attempt(&self, action: impl FnOnce()) {
        if let Err(payload) = catch_unwind(AssertUnwindSafe(action)) {
            self.fail(payload);
        }
    }
}

// Challenge includes the loaded image, stationary file, case, parent and
// actual leader. The nonce is sent only after the owner has the Child.
type Challenge = [u64; 12];
fn challenge(
    pin: &Pin,
    kind: u64,
    nonce: u64,
    pid: i32,
    parent: i32,
    group: i32,
    seq: u64,
) -> Challenge {
    let [a, b, c] = pin.image;
    let [dev, ino] = pin.inode;
    [
        nonce,
        a,
        b,
        c,
        dev,
        ino,
        kind,
        pid as u64,
        parent as u64,
        group as u64,
        seq,
        556,
    ]
}
fn receive(file: &File, end: u64) -> Challenge {
    let mut data = [[0; 8]; 12];
    assert!(
        transfer(file, data.as_flattened_mut(), false, end),
        "private challenge"
    );
    data.map(u64::from_ne_bytes)
}

struct ReadyGate {
    wire: File,
    ack: File,
    identity: Challenge,
    until: u64,
}
impl crate::worker::protocol::FrameIo for ReadyGate {
    fn input(&self) -> impl Read + '_ {
        io::stdin().lock()
    }
    fn output(&self) -> impl Write + '_ {
        &self.wire
    }
    fn codec(&self, phase: Phase) -> FrameCodec {
        assert_eq!(phase, Phase::Ready);
        let mut id = self.identity;
        id[10] = 2;
        assert!(transfer(
            &self.ack,
            id.map(u64::to_ne_bytes).as_flattened_mut(),
            true,
            self.until
        ));
        // There is deliberately no normal Ready release. The independent
        // control reader below remains active through Runtime initialization.
        loop {
            thread::park_timeout(remaining(self.until));
            if now() >= self.until {
                unsafe { libc::_exit(38) }
            }
        }
    }
}

#[test]
#[ignore = "only the admitted direct child of the startup fixture"]
fn startup_worker() {
    let Ok(env) = std::env::var(PRIVATE) else {
        return;
    };
    let [rx, tx, out, until, kind, parent, a, b, c, dev, ino]: [u64; 11] = env
        .split_whitespace()
        .map(|s| s.parse().unwrap())
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    let pin = Pin::open();
    assert!(pin.current() && pin.image == [a, b, c] && pin.inode == [dev, ino]);
    let pid = unsafe { libc::getpid() };
    let ppid = unsafe { libc::getppid() };
    let group = unsafe { libc::getpgrp() };
    assert!(pid > 1 && group == pid && parent == ppid as u64);
    assert_eq!(
        std::env::var("NEXTEST_TEST_NAME").unwrap(),
        CASES[kind as usize].1
    );
    // Only the fresh libtest image restores ordinary signal delivery.
    unsafe {
        let mut empty = std::mem::zeroed();
        assert_eq!(libc::sigemptyset(&mut empty), 0);
        assert_eq!(
            libc::pthread_sigmask(libc::SIG_SETMASK, &empty, std::ptr::null_mut()),
            0
        );
    }
    // SAFETY: the three distinct descriptor reservations below survive exec.
    let take = |fd: u64| unsafe { File::from_raw_fd(fd.try_into().unwrap()) };
    let (control, ack, wire) = (take(rx), take(tx), take(out));
    let mut nonce = [0; 8];
    assert!(transfer(&control, &mut nonce, false, until));
    let identity = challenge(&pin, kind, u64::from_ne_bytes(nonce), pid, ppid, group, 1);
    assert!(transfer(
        &ack,
        identity.map(u64::to_ne_bytes).as_flattened_mut(),
        true,
        until
    ));
    let mut byte = [0];
    if !transfer(&control, &mut byte, false, until) {
        unsafe { libc::_exit(36) }
    }
    assert_eq!((kind, byte), (BeforeReady as u64, [1]));
    thread::scope(|scope| {
        scope.spawn(move || {
            let _ = transfer(&control, &mut [0], false, until);
            unsafe { libc::_exit(38) }
        });
        crate::worker::server::run_fixture(ReadyGate {
            wire,
            ack,
            identity,
            until,
        })
        .unwrap();
    });
}

pub(in crate::worker::client) struct Launch {
    run: Run,
    trace: native_wait::LaunchTrace,
    held: Vec<File>,
    control: Option<File>,
    ack: File,
    guard: Option<Arc<Guard>>,
    process: std::sync::Weak<Process>,
}

#[derive(Debug)]
struct UnpublishedPanic(Arc<u64>);
#[derive(Debug)]
struct ObserverPanic(Arc<u64>);

impl Launch {
    pub(in crate::worker::client) fn spawn(&mut self, command: &mut Command) -> io::Result<Child> {
        assert!(self.run.pin.current());
        if !self.run.begin_spawn() {
            return Err(io::Error::from_raw_os_error(libc::ECANCELED));
        }
        self.trace.spawn(command)
    }
    fn returned(&mut self) {
        self.run.state.lock().launch_end = now() - self.run.origin;
    }
    pub(in crate::worker::client) fn owned(&mut self, process: &Arc<Process>) -> Result<()> {
        let result = catch_unwind(AssertUnwindSafe(|| self.validate(process)));
        if let Err(error) = result {
            self.control.take();
            resume_unwind(error);
        }
        let run = &self.run;
        match run.kind {
            BeforeReady => return Ok(()),
            Unpublished => {
                run.mark("panic");
                std::panic::panic_any(UnpublishedPanic(run.token.clone()));
            },
            ReportUnwind => {
                run.mark("owner_park");
                run.state
                    .wait_until("owner abort", remaining(run.cutoff()), |s| {
                        s.has("abort_owner").then_some(())
                    });
                assert!(run.state.lock().abort);
                run.mark("owner_wake");
            },
            LateChild | ExecQueued => {},
            _ => unreachable!(),
        }
        let mut s = run.state.lock();
        assert!(s.policy.cancelled && !s.release(true) && !s.release(false));
        drop(s);
        run.mark("denied");
        process.terminate();
        bail!("private launch cancelled")
    }

    fn validate(&mut self, process: &Arc<Process>) {
        self.returned();
        self.held.clear();
        self.trace.returned();
        let run = &self.run;
        let guard = process.1.as_ref().unwrap();
        self.guard = Some(guard.clone());
        self.process = Arc::downgrade(process);
        let pid = i32::try_from(process.pid()).unwrap();
        assert!(pid > 1 && run.kind.child());
        bootstrap::compare(run, pid);
        assert_eq!(run.state.lock().pid, pid);
        run.mark("owned");
        let until = run.at(if run.kind == LateChild { 15 } else { 10 });
        let nonce = rand::random::<u64>();
        assert_ne!(nonce, 0);
        assert!(transfer(
            self.control.as_ref().unwrap(),
            &mut nonce.to_ne_bytes(),
            true,
            until
        ));
        let id = receive(&self.ack, until);
        let expected = challenge(&run.pin, run.kind as u64, nonce, pid, run.parent, pid, 1);
        let valid = valid_challenge(&expected, &id) && run.pin.current();
        let enrolled = process.0.inspect(|child| guard.enroll(child, valid));
        assert!(enrolled);
        run.state.lock().challenge = json!([nonce, id]);
        run.mark("challenge");
    }
    pub(in crate::worker::client) fn receiving(&self, runtime: &mut WorkerRuntime) {
        let run = self.run.clone();
        let control = self.control.as_ref().unwrap().try_clone().unwrap();
        let ack = self.ack.try_clone().unwrap();
        run.mark("receive");
        runtime.probe = Some(Probe {
            on_block: Some(Box::new(move || {
                let until = run.at(10);
                let mut state = run.state.lock();
                assert!(state.release(true) && now() < until);
                let sent = unsafe { libc::write(control.as_raw_fd(), [1u8].as_ptr().cast(), 1) };
                drop(state);
                assert_eq!(sent, 1);
                run.mark("evaluate");
                let receipt = receive(&ack, until);
                let mut expected: Challenge =
                    serde_json::from_value(run.state.lock().challenge[1].clone()).unwrap();
                expected[10] = 2;
                assert_eq!(receipt, expected);
                assert!(native_wait::live(expected[7] as i32));
                run.mark("ready_park");
            })),
            ..Probe::default()
        });
    }
    pub(in crate::worker::client) fn received(&self, runtime: &WorkerRuntime) {
        let probe = runtime.probe.as_ref().unwrap();
        assert!(
            probe.io.stdout_would_block > 0
                && probe.body_appends == 0
                && runtime.transport.pending().is_empty()
        );
        self.run.mark("empty");
    }
}
fn valid_challenge(expected: &Challenge, actual: &Challenge) -> bool {
    actual == expected
        && i32::try_from(actual[7]).is_ok_and(|p| p > 1)
        && actual[7] == actual[9]
        && actual[0] != 0
}

use yinz_plugin_protocol::frame::FrameCodec;

enum Outcome {
    Error(anyhow::Error),
    Panic(Box<UnpublishedPanic>),
    Cancelled,
}

impl Outcome {
    fn check(&self, run: &Run) -> &'static str {
        match self {
            Self::Cancelled if run.kind.early_report() => "cancelled",
            Self::Panic(payload) if run.kind == Unpublished => {
                assert!(Arc::ptr_eq(&payload.0, &run.token));
                "unpublished"
            },
            Self::Error(error) if run.kind == BeforeReady => {
                assert_eq!(
                    error.to_string(),
                    "Steel worker exceeded 30 second deadline"
                );
                "deadline"
            },
            Self::Error(error) if run.kind.child() => {
                assert_eq!(error.to_string(), "private launch cancelled");
                "cancelled"
            },
            Self::Error(error) => {
                assert_eq!(error.to_string(), "spawn Steel worker");
                let errno = error
                    .downcast_ref::<io::Error>()
                    .and_then(io::Error::raw_os_error);
                assert_eq!(errno, Some(run.kind.error()), "{error:#}");
                match run.kind.error() {
                    libc::ENOENT => "ENOENT",
                    libc::ETIMEDOUT => "ETIMEDOUT",
                    libc::EPROTO => "EPROTO",
                    libc::ECANCELED => "ECANCELED",
                    _ => unreachable!(),
                }
            },
            _ => panic!("unexpected constructor result"),
        }
    }
}

fn owner(
    run: &Run,
    spawn: impl FnOnce(&mut Launch) -> Result<WorkerRuntime>,
    held: Vec<File>,
    control: File,
    ack: File,
    tx: &mpsc::Sender<Outcome>,
) {
    let mut launch = Launch {
        run: run.clone(),
        trace: native_wait::LaunchTrace::new(),
        held,
        control: Some(control),
        ack,
        guard: None,
        process: std::sync::Weak::new(),
    };
    // Keep the diagnostic writer and the result channel alive until the
    // initiating failure is latched. EOF must not win that race.
    run.attempt(|| {
        let outcome = construct(run, spawn, &mut launch);
        if !run.kind.early_report() {
            tx.send(outcome).unwrap();
        }
    });
}

fn construct(
    run: &Run,
    spawn: impl FnOnce(&mut Launch) -> Result<WorkerRuntime>,
    launch: &mut Launch,
) -> Outcome {
    let result = catch_unwind(AssertUnwindSafe(|| spawn(launch)));
    let outcome = match result {
        Ok(Ok(_)) => panic!("unexpected Ready"),
        Ok(Err(error)) => Outcome::Error(error),
        Err(payload) => match payload.downcast::<UnpublishedPanic>() {
            Ok(p) => Outcome::Panic(p),
            Err(other) => resume_unwind(other),
        },
    };
    if launch.guard.is_none() {
        launch.returned();
    }
    // A failed spawn can have no child and therefore no wait. Validate
    // the constructor first, retaining its full error chain even if the
    // expected errno matches but the independent wait evidence is absent.
    let mut validated = false;
    let checked = catch_unwind(AssertUnwindSafe(|| {
        let result = outcome.check(run);
        validated = true;
        verify_cleanup(run, launch);
        result
    }));
    let result = match checked {
        Ok(result) => result,
        Err(failure) => {
            // Latch the original before the owner's attempt records the
            // cleanup panic. A failed token check must still surface itself.
            match outcome {
                Outcome::Error(error) => run.fail(Box::new(error)),
                Outcome::Panic(payload) if validated => run.fail(payload),
                _ => {},
            }
            resume_unwind(failure);
        },
    };
    run.state.lock().result = Some(result);
    run.mark("result");
    outcome
}

fn verify_cleanup(run: &Run, launch: &mut Launch) {
    if let Some(guard) = &launch.guard {
        assert!(launch.process.upgrade().is_none());
        let cause = match run.kind {
            BeforeReady => Cause::Deadline,
            Unpublished => Cause::Drop,
            _ => Cause::Terminate,
        };
        let (at, direct, cached) = guard.cleanup(cause);
        let pid = run.state.lock().pid;
        run.state.lock().wait = json!({"owner":"Process","thread":format!("{:?}",thread::current().id()),"cause":format!("{cause:?}"),
            "pid":pid,"flags":0,"result":pid,"status":9,"at":at-run.origin,"echild":true,
            "selector":-pid,"group":0,"direct":if direct{"ok"}else{"ESRCH"},"cached":cached});
        run.mark("disposed");
    } else {
        assert!(!run.kind.child(), "missing startup guard");
        let pid = run.state.lock().pid;
        let at = launch.trace.refused(pid);
        launch.held.clear();
        run.state.lock().wait = json!({"owner":"std","thread":format!("{:?}",thread::current().id()),"pid":pid,"flags":0,"result":pid,
            "status":256,"at":at-run.origin,"echild":true});
        bootstrap::compare(run, pid);
        run.mark("refusal");
    }
}

struct Report(Arc<u64>, Outcome);

fn controller(
    run: &Run,
    driver: &mut bootstrap::Controller,
    rx: &mpsc::Receiver<Outcome>,
    tx: &mut Option<mpsc::Sender<Report>>,
) {
    // Builder may drop the unstarted owner (and the only diagnostic writer)
    // before returning its error. Only begin_spawn makes HELLO meaningful.
    let started = run
        .state
        .wait_until("owner launch", remaining(run.pre()), |s| {
            if s.has("spawn") {
                Some(true)
            } else {
                s.failure.is_some().then_some(false)
            }
        });
    if !started {
        run.mark("owner_start_aborted");
        return;
    }
    driver.drive(run);
    let outcome = if run.kind.early_report() {
        if run.kind == ReportUnwind {
            run.event("owner_park", run.at(10));
        }
        run.cancel();
        Outcome::Cancelled
    } else {
        let result = rx.recv_timeout(remaining(run.result_limit())).unwrap();
        run.cancel();
        result
    };
    let text = outcome.check(run);
    assert!(run.state.lock().result.is_none_or(|r| r == text));
    tx.as_ref()
        .unwrap()
        .send(Report(run.token.clone(), outcome))
        .unwrap();
    drop(tx.take());
    let mut s = run.state.lock();
    s.sent = Some(*run.token);
    s.events.push(("sent", now() - run.origin));
}
fn caller(run: &Run, rx: &mpsc::Receiver<Report>) {
    run.mark("caller_park");
    let abort = run
        .state
        .wait_until("final receive gate", remaining(run.cleanup()), |s| {
            (s.has("release_caller") || s.has("abort_caller")).then_some(s.abort)
        });
    run.mark(if abort { "caller_wake" } else { "caller_open" });
    if abort && !run.state.lock().has("spawn") {
        // No launch was admitted, so the controller has no result to send.
        return;
    }
    let Report(token, actual) = rx.recv_timeout(remaining(run.cleanup())).unwrap();
    assert!(Arc::ptr_eq(&token, &run.token));
    let result = actual.check(run);
    assert!(matches!(
        rx.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    let mut state = run.state.lock();
    assert!(state.sent == Some(*token) && !state.consumed);
    state.consumed = true;
    state.delivered = Some(*token);
    state.events.push(("received", now() - run.origin));
    state.events.push((result, now() - run.origin));
}

type Task = Box<dyn FnOnce() + Send>;
type SpawnHelper = fn(Task) -> io::Result<JoinHandle<()>>;

fn spawn_helper(task: Task) -> io::Result<JoinHandle<()>> {
    thread::Builder::new().spawn(task)
}

struct Helper {
    handle: Option<JoinHandle<()>>,
    joined: &'static str,
}
impl Helper {
    fn new(joined: &'static str) -> Self {
        Self {
            handle: None,
            joined,
        }
    }
    // Borrow each helper's channels across the catch. Unwinding the body
    // cannot disconnect a peer before attempt records the failure.
    fn start<T: Send + 'static>(
        &mut self,
        run: &Run,
        exit: &'static str,
        spawn: SpawnHelper,
        mut channels: T,
        body: impl FnOnce(&Run, &mut T) + Send + 'static,
    ) {
        let run = run.clone();
        self.handle = Some(
            spawn(Box::new(move || {
                run.attempt(|| body(&run, &mut channels));
                run.mark(exit);
            }))
            .with_context(|| format!("start {} thread", exit.trim_end_matches("_exit")))
            .unwrap_or_else(|error| resume_unwind(Box::new(error))),
        );
    }
    fn join(&mut self, run: &Run) {
        let Some(handle) = self.handle.as_ref() else {
            return;
        };
        // is_finished is independent of the last event inside the helper.
        while !handle.is_finished() {
            if now() >= run.cleanup() {
                if !run.state.lock().abort {
                    panic!("late {}", self.joined);
                }
                // A timeout always fails. Keep ownership through secondary
                // cleanup rather than detaching a live thread on unwind.
                if now() >= run.at(54) {
                    std::process::abort();
                }
            }
            thread::yield_now();
        }
        let timely = now() <= run.cleanup();
        if let Err(e) = self.handle.take().unwrap().join() {
            run.fail(e);
        }
        run.mark(self.joined);
        assert!(timely && now() <= run.cleanup());
    }
}

struct Setup {
    spawn_owner: SpawnHelper,
    spawn_worker: fn(Command, &mut Launch) -> Result<WorkerRuntime>,
    command: Command,
    driver: bootstrap::Controller,
    finish: Arc<File>,
    held: Vec<File>,
    control: File,
    ack: File,
}

fn prepare(run: &Run, binary: &Path) -> Setup {
    let mut command = Command::new(binary);
    let (input, control) = fixture::pipe();
    let (ack, output) = fixture::pipe();
    let null = File::options().write(true).open("/dev/null").unwrap();
    let wire = null.try_clone().unwrap();
    let (rx, tx, saved, sink) = (
        input.as_raw_fd(),
        output.as_raw_fd(),
        wire.as_raw_fd(),
        null.as_raw_fd(),
    );
    assert!([rx, tx, saved, sink].into_iter().all(|fd| fd > 2));
    let [a, b, c] = run.pin.image;
    let [dev, ino] = run.pin.inode;
    command
        .args(["--exact", ENTRY, "--ignored", "--nocapture"])
        .env(
            PRIVATE,
            format!(
                "{rx} {tx} {saved} {} {} {} {a} {b} {c} {dev} {ino}",
                run.cutoff(),
                run.kind as u64,
                run.parent
            ),
        );
    // SAFETY: only raw descriptor operations on distinct reservations held
    // through spawn. Preserve the real stdout pipe before hiding libtest.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(1, saved) < 0
                || libc::dup2(sink, 1) < 0
                || libc::fcntl(rx, libc::F_SETFD, 0) < 0
                || libc::fcntl(tx, libc::F_SETFD, 0) < 0
            {
                return Err(io::Error::from_raw_os_error(libc::EIO));
            }
            Ok(())
        });
    }
    let (driver, finish, mut held) = bootstrap::Pipes::prepare(run, &mut command);
    held.extend([input, output, null, wire]);
    Setup {
        spawn_owner: spawn_helper,
        spawn_worker: |command, launch| {
            WorkerRuntime::spawn(
                command,
                Box::new(|_, _, command| Ok(command)),
                transport::Fixture::Guarded,
                Some(launch),
            )
        },
        command,
        driver,
        finish,
        held,
        control,
        ack,
    }
}

fn supervise(run: &Run, setup: Setup) {
    let Setup {
        spawn_owner,
        spawn_worker,
        command,
        driver,
        finish,
        held,
        control,
        ack,
    } = setup;
    let (owner_tx, owner_rx) = mpsc::channel();
    let (final_tx, final_rx) = mpsc::channel();
    let mut control_thread = Helper::new("controller_join");
    let mut launch_thread = Helper::new("owner_join");
    let mut client = Helper::new("caller_join");
    let mut finish = Some(finish);
    run.mark("armed");
    run.attempt(|| {
        client.start(run, "caller_exit", spawn_helper, final_rx, |r, rx| {
            caller(r, rx)
        });
        run.event("caller_park", run.at(10));
        control_thread.start(
            run,
            "controller_exit",
            spawn_helper,
            (driver, owner_rx, Some(final_tx)),
            |r, (driver, rx, tx)| controller(r, driver, rx, tx),
        );
        launch_thread.start(run, "owner_exit", spawn_owner, owner_tx, move |r, tx| {
            owner(
                r,
                |launch| spawn_worker(command, launch),
                held,
                control,
                ack,
                tx,
            );
        });
        run.event(
            "sent",
            if run.kind.early_report() {
                run.at(10)
            } else {
                run.cleanup()
            },
        );
        let s = run.state.lock();
        assert!(!s.consumed && s.has("caller_park") && s.policy.cancelled);
        let pid = s.pid;
        drop(s);
        if run.kind == ReportUnwind {
            assert!(run.state.lock().has("owner_park") && native_wait::live(pid));
            run.mark("inject");
            std::panic::panic_any(ObserverPanic(run.observer.clone()));
        }
        control_thread.join(run);
        if run.kind == LateChild {
            run.pending(pid, pid);
            run.mark("completion");
            assert!(transfer(
                finish.as_ref().unwrap(),
                &mut [4],
                true,
                run.at(15)
            ));
        }
        launch_thread.join(run);
        assert!(!run.state.lock().consumed);
        run.mark("release_caller");
        client.join(run);
    });
    if run.state.lock().failure.is_some() {
        run.cancel();
        {
            let mut s = run.state.lock();
            s.abort = true;
            s.events.push(("abort", now() - run.origin));
        }
        run.attempt(|| run.mark("abort_owner"));
        run.attempt(|| run.mark("abort_caller"));
        drop(finish.take());
        for helper in [&mut control_thread, &mut launch_thread, &mut client] {
            run.attempt(|| helper.join(run));
        }
    }
    run.release_reservations();
    let first = run.state.lock().failure.take();
    if let Some(payload) = first {
        if let Some(error) = payload.downcast_ref::<anyhow::Error>() {
            eprintln!("Steel startup failed: {error:#}");
        }
        resume_unwind(payload)
    }
}

pub(super) fn run(input: &Inputs, kind: Kind) {
    let run = Run::new(input.origin, kind, input.pin.clone());
    assert!(run.parent > 1 && run.group > 0 && run.nonce != 0 && *run.token != 0);
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().canonicalize().unwrap();
    let absent = dir.join("absent");
    let missing = || {
        assert_eq!(temp.path().canonicalize().unwrap(), dir);
        assert_eq!(
            absent.symlink_metadata().unwrap_err().raw_os_error(),
            Some(libc::ENOENT)
        );
    };
    #[cfg(target_os = "linux")]
    let binary = Path::new("/proc/self/exe");
    #[cfg(target_os = "macos")]
    let binary = run.pin.path.as_path();
    let setup = prepare(
        &run,
        if kind.absent() {
            missing();
            &absent
        } else {
            binary
        },
    );
    let outcome = catch_unwind(AssertUnwindSafe(|| supervise(&run, setup)));
    let mut recovered = None;
    if let Err(payload) = outcome {
        if kind != ReportUnwind {
            resume_unwind(payload);
        }
        let panic = payload
            .downcast::<ObserverPanic>()
            .unwrap_or_else(|p| resume_unwind(p));
        assert!(Arc::ptr_eq(&panic.0, &run.observer));
        recovered = Some(*panic.0);
        run.mark("recovered");
    } else {
        assert_ne!(kind, ReportUnwind);
    }
    if kind.absent() {
        missing();
    }
    temp.close().unwrap();
    assert!(run.pin.current());
    let s = run.state.lock();
    assert!(s.secondary.is_empty());
    assert!(s.sent.is_some() && s.consumed && s.policy.cancelled && !s.handoff);
    let events = s
        .events
        .iter()
        .enumerate()
        .map(|(i, (name, time))| json!([i, name, time]))
        .collect::<Vec<_>>();
    let record = json!({"run":input.vars["NEXTEST_RUN_ID"],"case":kind.name(),"group":input.vars["NEXTEST_TEST_GROUP"],
        "config":input.vars["YINZ_STEEL_CONFIG"],"image":run.pin.image,"inode":run.pin.inode,
        "origin":run.origin,"nonce":run.nonce,"pid":s.pid,"parent":run.parent,"inherited":run.group,
        "grants":s.grants,"challenge":s.challenge,"wait":s.wait,"events":events,
        "expected":expected_result(kind),"result":s.result,"report":[s.sent,s.delivered],
        "unwind":if s.abort {json!([*run.observer,recovered,s.secondary.len()])}else{Value::Null},
        "launch_end":s.launch_end,"owner_thread":s.owner_thread,"evaluator":s.evaluator,"handoff":s.handoff,
        "limits":[run.pre()-run.origin,run.at(15)-run.origin,run.result_limit()-run.origin,run.cutoff()-run.origin,run.cleanup()-run.origin],
        "ns":now()-run.origin});
    drop(s);
    verdict::validate(&record, kind.name()).unwrap();
    println!(
        "Steel startup PID {} cleanup {}",
        record["pid"], record["wait"]
    );
    if input.vars.contains_key("YINZ_STEEL_TIMED_CASE") {
        println!("STEEL556 {record}");
    }
    assert!(now() <= run.at(54));
}

fn expected_result(kind: Kind) -> &'static str {
    match kind {
        Pending | Refused => "ETIMEDOUT",
        ShortExecGrant | ShortPromotionGrant => "EPROTO",
        BeforeReady => "deadline",
        Unpublished => "unpublished",
        LateChild | ReportUnwind | ExecQueued => "cancelled",
        ExecEnoent | ReportStop | WitnessClosed => "ENOENT",
        _ => "ECANCELED",
    }
}

pub(super) fn controls() {
    let pin = Arc::new(Pin::open());
    for started in [false, true] {
        let run = Run::new(now(), Pending, pin.clone());
        bootstrap::reservation_control(&run, started);
    }

    // Model pthread_create failure without exhausting threads. Drop the real
    // owner's captures before returning the error, just as Builder does.
    let run = Run::new(now(), ExecEnoent, pin.clone());
    let mut setup = prepare(&run, &run.pin.path);
    setup.spawn_owner = |task| {
        drop(task);
        Err(io::Error::from_raw_os_error(libc::EAGAIN))
    };
    let failure = catch_unwind(AssertUnwindSafe(|| supervise(&run, setup))).unwrap_err();
    let error = failure.downcast::<anyhow::Error>().unwrap();
    assert_eq!(error.to_string(), "start owner thread");
    assert_eq!(
        error.downcast_ref::<io::Error>().unwrap().raw_os_error(),
        Some(libc::EAGAIN)
    );
    let state = run.state.lock();
    assert!(state.abort && state.policy.cancelled && state.secondary.is_empty());
    assert!(state.reserved.is_none() && state.pid == 0 && state.wait.is_null());
    assert!(!state.has("spawn") && !state.has("owner_exit") && !state.has("owner_join"));
    for event in [
        "owner_start_aborted",
        "controller_exit",
        "controller_join",
        "caller_wake",
        "caller_exit",
        "caller_join",
    ] {
        assert!(state.has(event), "missing {event}");
    }
    drop(state);

    // Inject the typed panic before spawn. Its token is valid, but there is
    // deliberately no Process guard for the independent cleanup check.
    let run = Run::new(now(), Unpublished, pin.clone());
    let mut setup = prepare(&run, &run.pin.path);
    setup.spawn_worker =
        |_, launch| std::panic::panic_any(UnpublishedPanic(launch.run.token.clone()));
    let failure = catch_unwind(AssertUnwindSafe(|| supervise(&run, setup))).unwrap_err();
    let original = failure.downcast::<UnpublishedPanic>().unwrap();
    assert!(Arc::ptr_eq(&original.0, &run.token));
    let state = run.state.lock();
    assert!(state.abort && state.policy.cancelled && state.reserved.is_none());
    assert!(!state.has("spawn") && state.pid == 0 && state.wait.is_null());
    assert!(state.result.is_none() && state.sent.is_none());
    for event in ["controller_join", "owner_join", "caller_join"] {
        assert!(state.has(event), "missing {event}");
    }
    // The observer's aborted wait for the final report and the owner's
    // cleanup assertion can be recorded in either order.
    let diagnostics = state
        .secondary
        .iter()
        .map(|p| {
            p.downcast_ref::<&str>()
                .copied()
                .or_else(|| p.downcast_ref::<String>().map(String::as_str))
                .expect("unexpected secondary panic")
        })
        .collect::<Vec<_>>();
    assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");
    assert!(diagnostics.contains(&"missing startup guard"));
    assert!(diagnostics.contains(&"failed or late sent"));
    assert!(now() <= run.cleanup());
    drop(state);

    // An embedded NUL is rejected by std before a child can exist. Exercise
    // the real constructor and the same abort, disconnection and join paths.
    let run = Run::new(now(), ExecEnoent, pin);
    let mut setup = prepare(&run, &run.pin.path);
    setup.command.arg("invalid\0argument");
    let failure = catch_unwind(AssertUnwindSafe(|| supervise(&run, setup))).unwrap_err();
    let error = failure.downcast::<anyhow::Error>().unwrap();
    assert_eq!(error.to_string(), "spawn Steel worker");
    assert_eq!(
        error.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::InvalidInput
    );
    let state = run.state.lock();
    assert!(state.has("spawn") && state.abort && state.policy.cancelled);
    assert!(state.reserved.is_none() && state.pid == 0 && state.wait.is_null());
    for event in ["controller_join", "owner_join", "caller_join"] {
        assert!(state.has(event));
    }
    drop(state);

    let id = [1, 2, 3, 4, 5, 6, 7, 42, 21, 42, 1, 556];
    assert!(valid_challenge(&id, &id));
    for i in 0..id.len() {
        let mut bad = id;
        bad[i] ^= 1;
        assert!(!valid_challenge(&id, &bad));
    }
    for invalid in [0, 1, u64::MAX] {
        let mut bad = id;
        bad[7] = invalid;
        bad[9] = invalid;
        assert!(!valid_challenge(&bad, &bad));
    }
    for eval in [true, false] {
        let mut s = State::default();
        assert!(s.release(eval));
        assert!(!s.release(eval));
        s.policy.cancelled = true;
        assert!(!s.release(!eval));
    }
}

// Apply the same independent verdict in ordinary runs without relying on
// captured stdout. The verifier depends only on the wire record and case.
#[path = "../../../../xtask/src/test/steel/startup.rs"]
mod verdict;
