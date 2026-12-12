//! Only the libtest image exports waitpid. Forward unconditionally, including
//! calls from std before the first test and unrelated tests in a shared harness.
use super::*;
use libc::{c_int, pid_t};
use std::{
    cell::Cell,
    os::unix::process::ExitStatusExt,
    process::ExitStatus,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    thread::{self, ThreadId},
};

#[cfg(target_os = "linux")]
fn errno() -> *mut c_int {
    unsafe { libc::__errno_location() }
}
#[cfg(target_os = "macos")]
fn errno() -> *mut c_int {
    unsafe { libc::__error() }
}

#[cfg(target_os = "macos")]
type Wait = unsafe extern "C" fn(pid_t, *mut c_int, c_int) -> pid_t;
#[cfg(target_os = "macos")]
fn system_wait() -> Wait {
    // Also usable by an early unarmed caller. Cache only a libSystem address.
    use std::{ffi::c_void, sync::atomic::AtomicPtr};
    static SYMBOL: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    let mut address = SYMBOL.load(SeqCst);
    if address.is_null() {
        address = unsafe { libc::dlsym(libc::RTLD_NEXT, c"waitpid".as_ptr()) };
        if address.is_null() || address.cast_const() == waitpid as *const c_void {
            // There is no safe synthetic result for an unforwardable wait.
            std::process::abort();
        }
        SYMBOL.store(address, SeqCst);
    }
    unsafe { std::mem::transmute::<*mut c_void, Wait>(address) }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Call {
    pub(super) pid: pid_t,
    pub(super) flags: c_int,
    pub(super) result: pid_t,
    pub(super) error: c_int,
    pub(super) status: c_int,
    at: u64,
}
#[derive(Default)]
struct Trace {
    calls: [Call; 16],
    count: usize,
    // A pointer to the Guard, kept alive by the borrowed Process for this operation.
    progress: *const Progress,
}

thread_local! {
    static ACTIVE: Cell<*mut Trace> = const { Cell::new(std::ptr::null_mut()) };
}

#[unsafe(no_mangle)]
unsafe extern "C" fn waitpid(pid: pid_t, status: *mut c_int, flags: c_int) -> pid_t {
    let saved = unsafe { *errno() };
    let trace = ACTIVE.try_with(Cell::get).unwrap_or_default();
    // SAFETY: observe installs this pointer on the current thread only, for
    // the synchronous Child call, and clears it before reading the trace.
    let progress = unsafe { trace.as_ref().and_then(|t| t.progress.as_ref()) };
    if let Some(p) = progress
        && flags == 0
        && pid == p.pid
    {
        p.entered.fetch_add(1, SeqCst);
    }
    #[cfg(target_os = "macos")]
    let forward = system_wait();
    unsafe { *errno() = saved };
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::syscall(
            libc::SYS_wait4,
            pid,
            status,
            flags,
            std::ptr::null_mut::<libc::rusage>(),
        ) as pid_t
    };
    #[cfg(target_os = "macos")]
    let result = unsafe { forward(pid, status, flags) };
    let error = unsafe { *errno() };
    if let Some(t) = unsafe { trace.as_mut() } {
        if let Some(slot) = t.calls.get_mut(t.count) {
            *slot = Call {
                pid,
                flags,
                result,
                error,
                at: clock(),
                status: if result > 0 && !status.is_null() {
                    unsafe { *status }
                } else {
                    -1
                },
            };
        }
        t.count = t.count.saturating_add(1);
        if let Some(p) = progress {
            if result > 0 {
                p.consumed.store(true, SeqCst);
            }
            if result == -1 && error == libc::EINTR && flags == 0 && pid == p.pid {
                p.interrupted.fetch_add(1, SeqCst);
            }
        }
    }
    unsafe { *errno() = error };
    result
}

#[derive(Default)]
struct Progress {
    pid: pid_t,
    entered: AtomicUsize,
    interrupted: AtomicUsize,
    consumed: AtomicBool,
}

pub(super) fn peek(pid: pid_t, flags: c_int) -> Result<Option<i32>, i32> {
    if pid <= 1 {
        return Err(libc::EINVAL);
    }
    for _ in 0..8 {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                flags | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == -1 {
            let error = unsafe { *errno() };
            if error == libc::EINTR {
                continue;
            }
            return Err(error);
        }
        if result == 0 && info.si_signo == 0 && unsafe { info.si_pid() } == 0 {
            return Ok(None);
        }
        if result == 0
            && info.si_signo == libc::SIGCHLD
            && unsafe { info.si_pid() } == pid
            && info.si_code == libc::CLD_EXITED
        {
            return Ok(Some(unsafe { info.si_status() }));
        }
        return Err(libc::EINVAL);
    }
    Err(libc::EINTR)
}

pub(super) fn direct(pid: pid_t) -> bool {
    pid > 1 && peek(pid, libc::WEXITED) == Ok(None) && peek(pid, libc::WSTOPPED) == Ok(None)
}

pub(super) fn live(pid: pid_t) -> bool {
    pid > 1
        && unsafe { libc::getpgrp() != pid && libc::getpgid(pid) == pid }
        && peek(pid, libc::WEXITED) == Ok(None)
        && peek(pid, libc::WSTOPPED) == Ok(None)
}

pub(super) fn terminal(pid: pid_t, code: i32, until: u64) {
    loop {
        assert!(
            native_scope::now() < until,
            "waiting for PID {pid} exit {code}"
        );
        match peek(pid, libc::WEXITED) {
            Ok(None) => thread::yield_now(),
            result => return assert_eq!(result, Ok(Some(code))),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(in crate::worker::client) enum Cause {
    Status,
    Terminate,
    Deadline,
    Drop,
}

#[derive(Clone, Copy, Debug)]
struct Reap {
    thread: ThreadId,
    cause: Cause,
    status: ExitStatus,
    flags: i32,
    echild: bool,
    at: u64,
}
#[derive(Clone, Copy, Debug)]
struct Signals {
    thread: ThreadId,
    selector: pid_t,
    group: i32,
    direct: Result<(), Option<i32>>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Evidence {
    attempts: Option<Signals>,
    suppressed: Option<(ThreadId, pid_t, pid_t)>,
    reap: Option<Reap>,
    invalid: bool,
    cached: usize,
}

// Guard never owns a Child or waits for one. All authority transitions are
// serialized by Process. An enrollment is evidence, never a persistent permit.
pub(in crate::worker::client) struct Guard {
    progress: Progress,
    pub(in crate::worker::client) startup: bool,
    enrolled: AtomicBool,
    revoked: AtomicBool,
    rescue: AtomicBool,
    evidence: Mutex<Evidence>,
    group: Mutex<Option<(i32, i32)>>,
    destroyed: AtomicBool,
    cause: Mutex<Option<Cause>>,
}

impl Guard {
    pub(in crate::worker::client) fn new(pid: u32, startup: bool) -> Self {
        #[cfg(target_os = "macos")]
        system_wait();
        Self {
            startup,
            progress: Progress {
                pid: pid.try_into().unwrap_or(-1),
                ..Default::default()
            },
            enrolled: false.into(),
            revoked: false.into(),
            rescue: false.into(),
            evidence: Mutex::default(),
            group: Mutex::default(),
            destroyed: false.into(),
            cause: Mutex::default(),
        }
    }

    pub(in crate::worker::client) fn mark(&self, cause: Cause) {
        *self.cause.lock().unwrap_or_else(|e| e.into_inner()) = Some(cause);
    }
    pub(in crate::worker::client) fn cause(&self) -> Cause {
        self.cause
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .unwrap_or(Cause::Terminate)
    }

    // Both destructors can observe a cached status during panic cleanup.
    // Keep cleanup running on poison, but never certify a partial record.
    fn evidence(&self) -> std::sync::MutexGuard<'_, Evidence> {
        self.evidence.lock().unwrap_or_else(|poisoned| {
            self.revoked.store(true, SeqCst);
            let mut evidence = poisoned.into_inner();
            evidence.invalid = true;
            evidence
        })
    }

    pub(super) fn enroll(&self, child: &Child, verified: bool) -> bool {
        let pid = self.progress.pid;
        let ok = verified && !self.revoked.load(SeqCst) && child.id() == pid as u32 && live(pid);
        self.enrolled.store(ok, SeqCst);
        ok
    }

    // Only the immediate, successful WNOHANG no-event return may grant
    // permission for the following pair of signals under the same Child lock.
    pub(in crate::worker::client) fn permit(&self, child: &Child) -> bool {
        let pid = self.progress.pid;
        self.enrolled.swap(false, SeqCst)
            && !self.revoked.load(SeqCst)
            && child.id() == pid as u32
            && live(pid)
    }

    // Called only under Process's Child lock after a failed permit. A
    // missing image receipt can never authorize a process-group signal.
    pub(in crate::worker::client) fn failed_startup(&self, child: &mut Child) {
        if !self.startup {
            return;
        }
        self.evidence().invalid = true;
        if child.id() == self.progress.pid as u32 && direct(self.progress.pid) {
            let _ = child.kill();
        }
    }

    pub(in crate::worker::client) fn suppress(&self) -> bool {
        if !self.rescue.swap(false, SeqCst) {
            return false;
        }
        let pid = self.progress.pid;
        self.evidence().suppressed = Some((thread::current().id(), -pid, pid));
        true
    }

    pub(in crate::worker::client) fn signals(
        &self,
        selector: i32,
        group: i32,
        direct: &io::Result<()>,
    ) {
        let mut e = self.evidence();
        e.invalid |= e.attempts.is_some();
        e.attempts = Some(Signals {
            thread: thread::current().id(),
            selector,
            group,
            direct: direct.as_ref().map(|_| ()).map_err(io::Error::raw_os_error),
        });
    }

    pub(in crate::worker::client) fn observe(
        &self,
        cause: Cause,
        flags: i32,
        operation: impl FnOnce() -> io::Result<Option<ExitStatus>>,
    ) -> io::Result<Option<ExitStatus>> {
        if !ACTIVE.get().is_null() {
            self.evidence().invalid = true;
        }
        let enrolled = self.enrolled.swap(false, SeqCst);
        let mut trace = Trace {
            progress: &self.progress,
            ..Default::default()
        };
        let result = trace.run(operation);
        let mut e = self.evidence();
        // A cached Child status has no native calls and earns no credit.
        if let Some(reap) = &e.reap {
            let cached = matches!(result,Ok(Some(status)) if status == reap.status);
            e.invalid |= trace.count != 0 || !cached;
            e.cached += 1;
            return result;
        }
        let pid = self.progress.pid;
        let calls = trace.calls.get(..trace.count).unwrap_or_default();
        let Some((last, retries)) = calls.split_last() else {
            self.revoked.store(true, SeqCst);
            e.invalid = true;
            return result;
        };
        let valid = calls.iter().all(|c| c.pid == pid && c.flags == flags)
            && retries
                .iter()
                .all(|c| c.result == -1 && c.error == libc::EINTR);
        match result {
            Ok(None) if valid && flags == libc::WNOHANG && last.result == 0 => {
                self.enrolled.store(enrolled, SeqCst);
            },
            Ok(Some(status)) if valid && last.result == pid && last.status == status.into_raw() => {
                self.revoked.store(true, SeqCst);
                e.reap = Some(Reap {
                    thread: thread::current().id(),
                    cause,
                    status,
                    at: last.at,
                    flags,
                    echild: peek(pid, libc::WEXITED) == Err(libc::ECHILD),
                });
            },
            _ => {
                self.revoked.store(true, SeqCst);
                e.invalid = true;
            },
        }
        result
    }

    pub(super) fn verify(&self, cause: Cause, code: Option<i32>) -> ExitStatus {
        // Release the lock before any assertion or diagnostic can unwind.
        let e = *self.evidence();
        assert!(!e.invalid, "{e:?}");
        let reap = e.reap.as_ref().expect("missing consuming Steel wait");
        assert!(
            reap.cause == cause,
            "Steel wait expected {cause:?}, observed {:?}",
            reap.cause
        );
        assert_eq!(reap.thread, thread::current().id());
        assert!(reap.echild);
        assert!(self.revoked.load(SeqCst));
        assert_eq!(reap.status.code(), code);
        assert_eq!(
            e.suppressed,
            (code == Some(37)).then_some((reap.thread, -self.progress.pid, self.progress.pid))
        );
        if code.is_none() {
            let signals = e.attempts.as_ref().expect("missing production kill");
            assert_eq!(signals.thread, reap.thread);
            assert_eq!(signals.selector, -self.progress.pid);
            assert_eq!(signals.group, 0);
            let direct = signals.direct;
            assert_eq!(reap.status.signal(), Some(libc::SIGKILL));
            // The successful group kill can already have killed the leader.
            assert!(direct.is_ok() || direct == Err(Some(libc::ESRCH)));
        } else {
            assert!(e.attempts.is_none());
        }
        assert_eq!(
            reap.flags,
            if matches!(code, Some(36 | 38))
                || code == Some(23) && matches!(cause, Cause::Status | Cause::Deadline)
            {
                libc::WNOHANG
            } else {
                0
            }
        );
        println!(
            "Steel PID {} {e:?}, native wait entries={}, EINTR={}",
            self.progress.pid,
            self.progress.entered.load(SeqCst),
            self.progress.interrupted.load(SeqCst)
        );
        reap.status
    }

    pub(super) fn cleanup(&self, cause: Cause) -> (u64, bool, usize) {
        assert!(self.destroyed.load(SeqCst));
        self.verify(cause, None);
        let e = *self.evidence();
        (
            e.reap.unwrap().at,
            e.attempts.unwrap().direct.is_ok(),
            e.cached,
        )
    }

    pub(super) fn clean(&self) {
        assert!(self.destroyed.load(SeqCst));
        let e = *self.evidence();
        assert!(!e.invalid && e.reap.is_some(), "{e:?}");
    }
}

// Installed only after single-test admission. The waiter blocks the signal
// before withdrawing its pthread identity. Never restore an unsafe disposition
// while a directed pulse might still be pending.
pub(super) struct Pulses {
    old: libc::sigaction,
    target: Arc<Mutex<Option<libc::pthread_t>>>,
}

extern "C" fn noop(_: c_int) {}

impl Pulses {
    pub fn install() -> Self {
        unsafe {
            let mut old = std::mem::zeroed::<libc::sigaction>();
            assert_eq!(
                libc::sigaction(libc::SIGUSR1, std::ptr::null(), &mut old),
                0
            );
            assert!(matches!(old.sa_sigaction, libc::SIG_DFL | libc::SIG_IGN));
            let mut action = std::mem::zeroed::<libc::sigaction>();
            action.sa_sigaction = noop as *const () as usize;
            libc::sigemptyset(&mut action.sa_mask);
            assert_eq!(
                libc::sigaction(libc::SIGUSR1, &action, std::ptr::null_mut()),
                0
            );
            Self {
                old,
                target: Arc::default(),
            }
        }
    }

    pub fn waiter(&self) -> Waiter {
        Waiter(self.target.clone())
    }

    pub fn prove_pending(&self, guard: &Guard, until: u64) {
        let p = &guard.progress;
        for round in 1..=2 {
            loop {
                assert!(
                    native_scope::now() < until,
                    "no EINTR and native retry in round {round}"
                );
                assert!(!p.consumed.load(SeqCst));
                let target = self.target.lock().unwrap_or_else(|e| e.into_inner());
                let tid = target.expect("waiter returned before rescue");
                let entered = p.entered.load(SeqCst);
                if entered > round && p.interrupted.load(SeqCst) >= round {
                    assert!(live(p.pid));
                    break;
                }
                if entered == round {
                    assert_eq!(unsafe { libc::pthread_kill(tid, libc::SIGUSR1) }, 0);
                }
                drop(target);
                // Sample the ABI counters. Do not flood a waiter between retries.
                unsafe { libc::poll(std::ptr::null_mut(), 0, 1) };
            }
        }
    }

    pub fn restore(self) {
        assert!(self
            .target
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none());
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGUSR1, &self.old, std::ptr::null_mut()) },
            0
        );
    }
}

pub(super) struct Waiter(Arc<Mutex<Option<libc::pthread_t>>>);
impl Waiter {
    pub fn run(self, guard: &Guard, operation: impl FnOnce()) {
        let mut set = unsafe { std::mem::zeroed() };
        unsafe {
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, libc::SIGUSR1);
            assert_eq!(
                libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut()),
                0
            );
            *self.0.lock().unwrap() = Some(libc::pthread_self());
        }
        guard.rescue.store(true, SeqCst);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation));
        let mut target = self.0.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) },
            0
        );
        *target = None;
        drop(target);
        if let Err(payload) = result {
            std::panic::resume_unwind(payload);
        }
    }
}

// Also used in the wait interposer and after fork. Never panic or allocate.
pub(super) fn clock() -> u64 {
    #[cfg(target_os = "linux")]
    let clock = libc::CLOCK_MONOTONIC;
    #[cfg(target_os = "macos")]
    let clock = libc::CLOCK_UPTIME_RAW;
    let mut ts = unsafe { std::mem::zeroed() };
    if unsafe { libc::clock_gettime(clock, &mut ts) } != 0 {
        return u64::MAX;
    }
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64)
}

impl Trace {
    fn run<T>(&mut self, operation: impl FnOnce() -> T) -> T {
        struct Reset(*mut Trace);
        impl Drop for Reset {
            fn drop(&mut self) {
                ACTIVE.set(self.0);
            }
        }
        let _reset = Reset(ACTIVE.replace(self));
        operation()
    }
}

pub(super) struct LaunchTrace {
    trace: Trace,
    thread: ThreadId,
    restored: bool,
}

impl LaunchTrace {
    pub fn new() -> Self {
        #[cfg(target_os = "macos")]
        system_wait();
        Self {
            trace: Trace::default(),
            thread: thread::current().id(),
            restored: false,
        }
    }

    pub fn spawn(&mut self, command: &mut Command) -> io::Result<Child> {
        struct Mask<'a>(libc::sigset_t, &'a mut bool);
        impl Drop for Mask<'_> {
            fn drop(&mut self) {
                *self.1 = unsafe {
                    libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut())
                } == 0;
            }
        }
        let mut old = unsafe { std::mem::zeroed() };
        let mut all = unsafe { std::mem::zeroed() };
        unsafe {
            assert_eq!(libc::sigfillset(&mut all), 0);
            assert_eq!(libc::pthread_sigmask(libc::SIG_SETMASK, &all, &mut old), 0);
        }
        let _mask = Mask(old, &mut self.restored);
        self.trace.run(|| command.spawn())
    }

    fn consumption(&self, pid: pid_t, owner: ThreadId) -> Option<u64> {
        let (last, retries) = self.trace.calls.get(..self.trace.count)?.split_last()?;
        (pid > 1
            && owner == self.thread
            && self.restored
            && retries
                .iter()
                .all(|c| c.pid == pid && c.flags == 0 && c.result == -1 && c.error == libc::EINTR)
            && last.pid == pid
            && last.flags == 0
            && last.result == pid
            && last.status == 1 << 8)
            .then_some(last.at)
    }
    pub fn refused(&self, pid: pid_t) -> u64 {
        let at = self
            .consumption(pid, thread::current().id())
            .expect("missing std spawn wait");
        assert_eq!(peek(pid, libc::WEXITED), Err(libc::ECHILD));
        at
    }
    pub fn returned(&self) {
        assert_eq!(self.thread, thread::current().id());
        assert!(self.restored && self.trace.count == 0);
    }
}

pub(super) fn controls() {
    let mut t = LaunchTrace::new();
    t.restored = true;
    let owner = thread::current().id();
    let good = Call {
        pid: 42,
        result: 42,
        status: 256,
        at: 5,
        ..Call::default()
    };
    t.trace.calls[0] = good;
    t.trace.count = 1;
    assert_eq!(t.consumption(42, owner), Some(5));
    let other = thread::spawn(|| thread::current().id()).join().unwrap();
    assert_eq!(t.consumption(42, other), None);
    for bad in [
        Call { pid: 43, ..good },
        Call { result: 43, ..good },
        Call { status: 9, ..good },
        Call {
            flags: libc::WNOHANG,
            ..good
        },
    ] {
        t.trace.calls[0] = bad;
        assert_eq!(t.consumption(42, owner), None);
    }
    t.trace.calls[0] = good;
    t.trace.calls[1] = good;
    for count in [0, 2, 17] {
        t.trace.count = count;
        assert_eq!(t.consumption(42, owner), None);
    }
}

use yinz_plugin_protocol::supervisor::{
    NativeExit, NativeObserver, Retirement, RetirementOutcome, SignalStep, WaitStage,
};

impl std::fmt::Debug for Guard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Guard").field(&self.progress.pid).finish()
    }
}

impl NativeObserver for Guard {
    fn suppress_pair(&self, child: &mut Child) -> bool {
        if !self.permit(child) {
            self.failed_startup(child);
            return true;
        }
        self.suppress()
    }
    fn wait(
        &self,
        stage: WaitStage,
        pid: i32,
        _blocking: bool,
        native: &mut dyn FnMut() -> io::Result<Option<NativeExit>>,
    ) -> io::Result<Option<NativeExit>> {
        if self.revoked.load(SeqCst) || pid != self.progress.pid {
            self.evidence().invalid = true;
            return Err(io::Error::from_raw_os_error(libc::ECHILD));
        }
        let result = native();
        if stage == WaitStage::Status && matches!(result, Ok(Some(_))) {
            self.mark(Cause::Status);
        }
        result
    }
    fn signal(
        &self,
        step: SignalStep,
        selector: i32,
        signal: i32,
        native: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<()> {
        let pid = self.progress.pid;
        if self.revoked.load(SeqCst)
            || signal != libc::SIGKILL
            || selector
                != if step == SignalStep::Direct {
                    pid
                } else {
                    -pid
                }
        {
            self.evidence().invalid = true;
            return Err(io::Error::from_raw_os_error(libc::EPERM));
        }
        // The live-only permit covers exactly the pair. It never authorizes
        // another group signal against a terminal leader.
        if step == SignalStep::FinalGroup {
            return Err(io::Error::from_raw_os_error(libc::EPERM));
        }
        let result = native();
        if step == SignalStep::InitialGroup {
            *self.group.lock().unwrap() = Some((selector, if result.is_ok() { 0 } else { -1 }));
        } else {
            let (selector, group) = self.group.lock().unwrap().take().unwrap();
            self.signals(selector, group, &result);
        }
        result
    }
    fn consume(
        &self,
        pid: u32,
        nonblocking: bool,
        native: &mut dyn FnMut() -> io::Result<Option<ExitStatus>>,
    ) -> io::Result<Option<ExitStatus>> {
        if pid != self.progress.pid as u32 || self.revoked.load(SeqCst) {
            self.evidence().invalid = true;
            return Err(io::Error::from_raw_os_error(libc::ECHILD));
        }
        self.observe(
            self.cause(),
            if nonblocking { libc::WNOHANG } else { 0 },
            native,
        )
    }
    fn cached(&self, retire: &mut dyn FnMut() -> Retirement) -> Retirement {
        let mut report = None;
        let _ = self.observe(self.cause(), 0, || {
            let cached = retire();
            let status = match cached.outcome {
                RetirementOutcome::Reaped(status) => Some(status),
                _ => None,
            };
            report = Some(cached);
            Ok(status)
        });
        report.unwrap()
    }
    fn destroyed(&self) {
        self.destroyed.store(true, SeqCst);
    }
}

pub(super) fn traced_wait(
    operation: impl FnOnce() -> io::Result<Option<ExitStatus>>,
) -> (io::Result<Option<ExitStatus>>, Vec<Call>) {
    let mut trace = Trace::default();
    let nested = !ACTIVE.get().is_null();
    let result = trace.run(operation);
    // Empty is a failed observation, including a nested or overflowing trace.
    let calls = if nested {
        &[][..]
    } else {
        trace.calls.get(..trace.count).unwrap_or_default()
    };
    (result, calls.to_vec())
}
