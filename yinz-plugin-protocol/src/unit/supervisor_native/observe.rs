use libc::{c_int, id_t, idtype_t, pid_t, siginfo_t};
use nix::errno::Errno;
use std::cell::RefCell;
use std::io;
use yinz_plugin_protocol::supervisor::{probe_signal_binding, NativeExit};

const PROBE_ERRNO: c_int = libc::EDOM;
pub(super) const OBSERVE: c_int = libc::WEXITED | libc::WNOWAIT;
pub(super) const PEEK: c_int = OBSERVE | libc::WNOHANG;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Call {
    pub returned: c_int,
    pub errno: c_int,
}

impl Call {
    fn capture(returned: c_int) -> Self {
        Self {
            returned,
            errno: Errno::last_raw(),
        }
    }

    fn restore(self) -> c_int {
        Errno::set_raw(self.errno);
        self.returned
    }

    fn denied(errno: c_int) -> Self {
        Self {
            returned: -1,
            errno,
        }
    }

    fn result(self) -> io::Result<c_int> {
        if self.returned == -1 {
            Err(io::Error::from_raw_os_error(self.errno))
        } else {
            Ok(self.returned)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Event {
    SignalProbe(pid_t, c_int),
    Lookup(pid_t),
    RefusedSignal(pid_t, c_int, Refusal),
    Signal {
        selector: pid_t,
        leader: Option<NativeExit>,
        live_member: Option<pid_t>,
        call: Call,
    },
    Observe {
        kind: idtype_t,
        id: id_t,
        flags: c_int,
        call: Call,
    },
    Reap {
        pid: pid_t,
        flags: c_int,
        call: Call,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    Unenrolled,
    UnexpectedAttempt,
    MemberGroup(Result<pid_t, c_int>),
    MemberNotLive(Result<Option<NativeExit>, c_int>),
    LeaderNotReserved(Result<Option<NativeExit>, c_int>),
}

struct Enrollment {
    leader: pid_t,
    group: pid_t,
    member: pid_t,
    expected_exit: NativeExit,
    next_signal: usize,
}

impl Enrollment {
    fn signal(&mut self, selector: pid_t, signal: c_int, incoming_errno: c_int) -> Event {
        match self.forward(selector, signal, incoming_errno) {
            Ok(event) => event,
            Err(reason) => Event::RefusedSignal(selector, signal, reason),
        }
    }

    fn forward(
        &mut self,
        selector: pid_t,
        signal: c_int,
        incoming_errno: c_int,
    ) -> Result<Event, Refusal> {
        let natural = matches!(self.expected_exit, NativeExit::Exited(_));
        let (expected_selector, final_group) = match (natural, self.next_signal) {
            (false, 0) => (-self.group, false),
            (false, 1) => (self.leader, false),
            (false, 2) | (true, 0) => (-self.group, true),
            _ => return Err(Refusal::UnexpectedAttempt),
        };
        if selector != expected_selector || signal != libc::SIGKILL {
            return Err(Refusal::UnexpectedAttempt);
        }
        let live_member = if natural {
            let group = group_of(self.member);
            if group != Ok(self.group) {
                return Err(Refusal::MemberGroup(group));
            }
            let member = peek(self.member);
            if member != Ok(None) {
                return Err(Refusal::MemberNotLive(member));
            }
            Some(self.member)
        } else {
            None
        };
        // The direct child's reservation is the last independent check before
        // calling the kernel. The initial and direct attempts may race exit.
        let witness = peek(self.leader);
        let leader = match witness {
            Ok(Some(exit)) if exit == self.expected_exit => Some(exit),
            Ok(None) if !final_group => None,
            _ => return Err(Refusal::LeaderNotReserved(witness)),
        };
        Errno::set_raw(incoming_errno);
        let call = Call::capture(real::kill(selector, signal));
        self.next_signal += 1;
        Ok(Event::Signal {
            selector,
            leader,
            live_member,
            call,
        })
    }
}

enum Mode {
    SignalProbe(pid_t),
    LookupProbe,
    Armed(Option<Enrollment>),
}

struct State {
    mode: Mode,
    events: [Option<Event>; 32],
    len: usize,
    overflow: bool,
}

impl State {
    fn record(&mut self, event: Event) {
        if let Some(slot) = self.events.get_mut(self.len) {
            *slot = Some(event);
            self.len += 1;
        } else {
            self.overflow = true;
        }
    }
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

// Use fallible TLS and borrowing in the C wrappers. A reentrant or unrelated
// signal attempt cannot acquire an enrollment.
fn with_state<T>(access: impl FnOnce(&mut State) -> T) -> Option<T> {
    STATE
        .try_with(|slot| {
            let mut state = slot.try_borrow_mut().ok()?;
            state.as_mut().map(access)
        })
        .ok()
        .flatten()
}

pub(super) fn prepare() {
    real::prepare();
}

pub(super) struct Guard;

impl Guard {
    pub fn arm() -> Self {
        let pid = nix::unistd::getpid().as_raw();
        STATE.with_borrow_mut(|slot| {
            assert!(slot.is_none(), "native observation is already active");
            *slot = Some(State {
                mode: Mode::SignalProbe(pid),
                events: [None; 32],
                len: 0,
                overflow: false,
            });
        });
        // Establish the guard's lifetime before either preflight assertion.
        let guard = Self;
        assert_eq!(
            probe_signal_binding()
                .expect_err("rlib kill bypassed its wrapper")
                .raw_os_error(),
            Some(PROBE_ERRNO),
        );
        assert_eq!(guard.trace(), [Event::SignalProbe(pid, 0)]);
        with_state(|state| state.mode = Mode::LookupProbe).expect("lookup probe state");
        let result = nix::unistd::getpgid(Some(nix::unistd::Pid::from_raw(0)));
        assert_eq!(result, Err(Errno::from_raw(PROBE_ERRNO)));
        assert_eq!(
            guard.trace(),
            [Event::SignalProbe(pid, 0), Event::Lookup(0)]
        );
        with_state(|state| {
            state.mode = Mode::Armed(None);
            state.len = 0;
        })
        .expect("arm native observation");
        guard
    }

    pub fn enroll(&self, leader: pid_t, group: pid_t, member: pid_t, expected_exit: NativeExit) {
        assert!(
            self.trace().is_empty(),
            "unexpected native operations during spawn"
        );
        assert!(leader > 1 && group == leader && member > 1 && member != leader);
        assert_ne!(group, nix::unistd::getpgrp().as_raw());
        assert_eq!(peek(leader), Ok(None));
        assert_eq!(peek(member), Ok(None));
        assert_eq!(group_of(leader), Ok(group));
        assert_eq!(group_of(member), Ok(group));
        with_state(|state| {
            assert!(matches!(state.mode, Mode::Armed(None)));
            state.mode = Mode::Armed(Some(Enrollment {
                leader,
                group,
                member,
                expected_exit,
                next_signal: 0,
            }));
        })
        .expect("enroll native observation");
    }

    pub fn trace(&self) -> Vec<Event> {
        with_state(|state| {
            assert!(!state.overflow, "native trace overflow");
            state.events[..state.len]
                .iter()
                .flatten()
                .copied()
                .collect()
        })
        .expect("read native observation")
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        STATE.with_borrow_mut(|slot| *slot = None);
    }
}

// The definitions below replace libc's for this whole executable, including
// std and every dependency. Each has libc's signature and passes its arguments
// on unchanged, or fails without touching them. Native forwarding bypasses the
// definitions, and so do all fixture-side waits.

#[expect(
    unsafe_code,
    reason = "replaces the libc symbol to observe its callers"
)]
#[unsafe(no_mangle)]
extern "C" fn kill(selector: pid_t, signal: c_int) -> c_int {
    let incoming_errno = Errno::last_raw();
    with_state(|state| {
        let (event, call) = match &mut state.mode {
            Mode::SignalProbe(pid) if (selector, signal) == (*pid, 0) => (
                Event::SignalProbe(selector, signal),
                Call::denied(PROBE_ERRNO),
            ),
            Mode::Armed(Some(enrollment)) if state.len < state.events.len() => {
                let event = enrollment.signal(selector, signal, incoming_errno);
                let call = match event {
                    Event::Signal { call, .. } => call,
                    _ => Call::denied(libc::EPERM),
                };
                (event, call)
            },
            _ => (
                Event::RefusedSignal(selector, signal, Refusal::Unenrolled),
                Call::denied(libc::EPERM),
            ),
        };
        state.record(event);
        call
    })
    .unwrap_or_else(|| Call::denied(libc::EPERM))
    .restore()
}

#[expect(
    unsafe_code,
    reason = "replaces the libc symbol to observe its callers"
)]
#[unsafe(no_mangle)]
extern "C" fn getpgid(pid: pid_t) -> pid_t {
    let incoming_errno = Errno::last_raw();
    let denied = with_state(|state| {
        state.record(Event::Lookup(pid));
        Call::denied(if matches!(state.mode, Mode::LookupProbe) && pid == 0 {
            PROBE_ERRNO
        } else {
            libc::EPERM
        })
    });
    match denied {
        Some(call) => call.restore(),
        None => {
            Errno::set_raw(incoming_errno);
            real::getpgid(pid)
        },
    }
}

/// # Safety
///
/// As for libc's waitid: `info` is null or points to a writable `siginfo_t`.
#[expect(
    unsafe_code,
    reason = "replaces the libc symbol to observe its callers"
)]
#[unsafe(no_mangle)]
unsafe extern "C" fn waitid(kind: idtype_t, id: id_t, info: *mut siginfo_t, flags: c_int) -> c_int {
    // SAFETY: the caller meets the same requirement.
    let call = Call::capture(unsafe { real::waitid(kind, id, info, flags) });
    with_state(|state| {
        state.record(Event::Observe {
            kind,
            id,
            flags,
            call,
        })
    });
    call.restore()
}

/// # Safety
///
/// As for libc's waitpid: `status` is null or points to a writable `c_int`.
#[expect(
    unsafe_code,
    reason = "replaces the libc symbol to observe its callers"
)]
#[unsafe(no_mangle)]
unsafe extern "C" fn waitpid(pid: pid_t, status: *mut c_int, flags: c_int) -> pid_t {
    // SAFETY: the caller meets the same requirement.
    let call = Call::capture(unsafe { real::waitpid(pid, status, flags) });
    with_state(|state| state.record(Event::Reap { pid, flags, call }));
    call.restore()
}

pub(super) fn group_of(pid: pid_t) -> Result<pid_t, c_int> {
    let call = Call::capture(real::getpgid(pid));
    if call.returned == -1 {
        Err(call.errno)
    } else {
        Ok(call.returned)
    }
}

#[expect(
    unsafe_code,
    reason = "a safe wrapper would call the replaced waitid and record this wait"
)]
pub(super) fn peek(pid: pid_t) -> Result<Option<NativeExit>, c_int> {
    if pid <= 1 {
        return Err(libc::EINVAL);
    }
    // Retry EINTR without allowing an indefinitely interrupted guard to forward.
    for _ in 0..8 {
        // SAFETY: siginfo_t is plain integers and pointers, which accept zero.
        let mut info: siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is writable for the whole call.
        let call =
            Call::capture(unsafe { real::waitid(libc::P_PID, pid as id_t, &mut info, PEEK) });
        if call.returned == -1 {
            if call.errno == libc::EINTR {
                continue;
            }
            return Err(call.errno);
        }
        if info.si_signo == 0 {
            return Ok(None);
        }
        // SAFETY: waitid fills in the SIGCHLD fields, and zeroes are valid too.
        let (waited, status) = unsafe { (info.si_pid(), info.si_status()) };
        if info.si_signo != libc::SIGCHLD || waited != pid {
            return Err(libc::EINVAL);
        }
        return match info.si_code {
            libc::CLD_EXITED => Ok(Some(NativeExit::Exited(status))),
            libc::CLD_KILLED | libc::CLD_DUMPED => Ok(Some(NativeExit::Signaled(status))),
            _ => Err(libc::EINVAL),
        };
    }
    Err(libc::EINTR)
}

// Used only for an already-terminal direct child established by peek().
#[expect(
    unsafe_code,
    reason = "a safe wrapper would call the replaced waitpid and record this wait"
)]
pub(super) fn consume(pid: pid_t) -> io::Result<std::process::ExitStatus> {
    use std::os::unix::process::ExitStatusExt;
    let mut status = 0;
    // WNOHANG bounds fallback even if a fixture assertion failed.
    for _ in 0..8 {
        // SAFETY: `status` is writable for the whole call.
        let call = Call::capture(unsafe { real::waitpid(pid, &mut status, libc::WNOHANG) });
        match call.result() {
            Ok(waited) if waited == pid => return Ok(std::process::ExitStatus::from_raw(status)),
            Ok(_) => return Err(io::Error::other("terminal fixture was not reaped")),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {},
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::from_raw_os_error(libc::EINTR))
}

#[cfg(target_os = "linux")]
#[expect(
    unsafe_code,
    reason = "reaches the kernel without the libc functions replaced above"
)]
mod real {
    use super::*;

    pub(super) fn prepare() {}

    pub(super) fn kill(pid: pid_t, signal: c_int) -> c_int {
        // SAFETY: kill takes two integers and touches no memory.
        unsafe { libc::syscall(libc::SYS_kill, pid, signal) as c_int }
    }

    pub(super) fn getpgid(pid: pid_t) -> pid_t {
        // SAFETY: getpgid takes an integer and touches no memory.
        unsafe { libc::syscall(libc::SYS_getpgid, pid) as pid_t }
    }

    /// # Safety
    ///
    /// `info` is null or points to a writable `siginfo_t`.
    pub(super) unsafe fn waitid(
        kind: idtype_t,
        id: id_t,
        info: *mut siginfo_t,
        flags: c_int,
    ) -> c_int {
        // SAFETY: the kernel writes only to `info`, as the caller allows. It
        // skips the null usage record.
        unsafe {
            libc::syscall(
                libc::SYS_waitid,
                kind,
                id,
                info,
                flags,
                std::ptr::null_mut::<libc::rusage>(),
            ) as c_int
        }
    }

    /// # Safety
    ///
    /// `status` is null or points to a writable `c_int`.
    pub(super) unsafe fn waitpid(pid: pid_t, status: *mut c_int, flags: c_int) -> pid_t {
        // SAFETY: the kernel writes only to `status`, as the caller allows. It
        // skips the null usage record.
        unsafe {
            libc::syscall(
                libc::SYS_wait4,
                pid,
                status,
                flags,
                std::ptr::null_mut::<libc::rusage>(),
            ) as pid_t
        }
    }
}

#[cfg(target_os = "macos")]
#[expect(
    unsafe_code,
    reason = "reaches libSystem's functions behind the ones replaced above"
)]
mod real {
    use super::*;
    use std::ffi::{c_void, CStr};
    use std::sync::OnceLock;

    type Kill = unsafe extern "C" fn(pid_t, c_int) -> c_int;
    type Getpgid = unsafe extern "C" fn(pid_t) -> pid_t;
    type Waitid = unsafe extern "C" fn(idtype_t, id_t, *mut siginfo_t, c_int) -> c_int;
    type Waitpid = unsafe extern "C" fn(pid_t, *mut c_int, c_int) -> pid_t;

    static KILL: OnceLock<Kill> = OnceLock::new();
    static GETPGID: OnceLock<Getpgid> = OnceLock::new();
    static WAITID: OnceLock<Waitid> = OnceLock::new();
    static WAITPID: OnceLock<Waitpid> = OnceLock::new();

    fn resolve(symbol: &CStr, wrapper: *const c_void) -> *mut c_void {
        // SAFETY: symbol is NUL-terminated and RTLD_NEXT skips this executable.
        let resolved = unsafe { libc::dlsym(libc::RTLD_NEXT, symbol.as_ptr()) };
        assert!(
            !resolved.is_null() && !std::ptr::eq(resolved, wrapper),
            "{symbol:?}"
        );
        resolved
    }

    pub(super) fn prepare() {
        // SAFETY: each checked pointer is the matching libSystem C symbol.
        unsafe {
            KILL.get_or_init(|| {
                std::mem::transmute::<*mut c_void, Kill>(resolve(
                    c"kill",
                    super::kill as *const c_void,
                ))
            });
            GETPGID.get_or_init(|| {
                std::mem::transmute::<*mut c_void, Getpgid>(resolve(
                    c"getpgid",
                    super::getpgid as *const c_void,
                ))
            });
            WAITID.get_or_init(|| {
                std::mem::transmute::<*mut c_void, Waitid>(resolve(
                    c"waitid",
                    super::waitid as *const c_void,
                ))
            });
            WAITPID.get_or_init(|| {
                std::mem::transmute::<*mut c_void, Waitpid>(resolve(
                    c"waitpid",
                    super::waitpid as *const c_void,
                ))
            });
        }
    }

    pub(super) fn kill(pid: pid_t, signal: c_int) -> c_int {
        match KILL.get() {
            // SAFETY: kill takes two integers and touches no memory.
            Some(call) => unsafe { call(pid, signal) },
            None => Call::denied(libc::ENOSYS).restore(),
        }
    }

    pub(super) fn getpgid(pid: pid_t) -> pid_t {
        match GETPGID.get() {
            // SAFETY: getpgid takes an integer and touches no memory.
            Some(call) => unsafe { call(pid) },
            None => Call::denied(libc::ENOSYS).restore(),
        }
    }

    /// # Safety
    ///
    /// `info` is null or points to a writable `siginfo_t`.
    pub(super) unsafe fn waitid(
        kind: idtype_t,
        id: id_t,
        info: *mut siginfo_t,
        flags: c_int,
    ) -> c_int {
        match WAITID.get() {
            // SAFETY: the caller meets the same requirement.
            Some(call) => unsafe { call(kind, id, info, flags) },
            None => Call::denied(libc::ENOSYS).restore(),
        }
    }

    /// # Safety
    ///
    /// `status` is null or points to a writable `c_int`.
    pub(super) unsafe fn waitpid(pid: pid_t, status: *mut c_int, flags: c_int) -> pid_t {
        match WAITPID.get() {
            // SAFETY: the caller meets the same requirement.
            Some(call) => unsafe { call(pid, status, flags) },
            None => Call::denied(libc::ENOSYS).restore(),
        }
    }
}
