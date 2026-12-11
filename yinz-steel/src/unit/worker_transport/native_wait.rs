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
struct Call {
    pid: pid_t,
    flags: c_int,
    result: pid_t,
    error: c_int,
    status: c_int,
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

fn peek(pid: pid_t, flags: c_int) -> Result<Option<i32>, i32> {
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
}

// Guard never owns a Child or waits for one. All authority transitions are
// serialized by Process. An enrollment is evidence, never a persistent permit.
pub(in crate::worker::client) struct Guard {
    progress: Progress,
    enrolled: AtomicBool,
    revoked: AtomicBool,
    rescue: AtomicBool,
    evidence: Mutex<Evidence>,
    cause: Mutex<Option<Cause>>,
}

impl Guard {
    pub(in crate::worker::client) fn new(pid: u32) -> Self {
        #[cfg(target_os = "macos")]
        system_wait();
        Self {
            progress: Progress {
                pid: pid.try_into().unwrap_or(-1),
                ..Default::default()
            },
            enrolled: false.into(),
            revoked: false.into(),
            rescue: false.into(),
            evidence: Mutex::default(),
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
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                ACTIVE.set(std::ptr::null_mut());
            }
        }
        let enrolled = self.enrolled.swap(false, SeqCst);
        let mut trace = Trace {
            progress: &self.progress,
            ..Default::default()
        };
        ACTIVE.set(&raw mut trace);
        let reset = Reset;
        let result = operation();
        drop(reset);
        let mut e = self.evidence();
        // A cached Child status has no native calls and earns no credit.
        if let Some(reap) = &e.reap {
            let cached = matches!(result,Ok(Some(status)) if status == reap.status);
            e.invalid |= trace.count != 0 || !cached;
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
            if matches!(code, Some(36 | 38)) {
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

    pub(super) fn clean(&self) {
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
