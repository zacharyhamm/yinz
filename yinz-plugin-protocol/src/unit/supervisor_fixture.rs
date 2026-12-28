use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{PipeReader, PipeWriter, Read, Write};
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub(crate) const EXIT: i32 = 37;
pub(super) const FALLBACK_EXIT: i32 = 93;
const PROC_SELF_FD: &str = "/proc/self/fd";
// Open the inherited pipe ends on single-digit descriptors in the shell.
// Dash only accepts single-digit operands for <& and >&. This runs after
// exec, when Rust's close-on-exec spawn descriptors are already gone.
pub(crate) const READY: &str = r#"
exec 8<"$YINZ_TEST_RUNNER_CONTROL_PATH" 9>"$YINZ_TEST_RUNNER_READY_PATH"
printf '%s\n' "$$" >&9 || exit 94
"#;
pub(crate) const GATE_LOOP: &str = r#"
while IFS= read -r request <&8; do
    case "$request" in
        ping) printf 'pong\n' >&9 || exit 94 ;;
        exit) exit 37 ;;
        *) exit 94 ;;
    esac
done
exit 93
"#;

pub(crate) fn signal_matches(errno: Option<i32>, outcome: &SignalOutcome) -> bool {
    match (errno, outcome) {
        (None, SignalOutcome::Sent) | (Some(libc::ESRCH), SignalOutcome::Missing) => true,
        (Some(errno), SignalOutcome::Failed(error)) => {
            errno != libc::ESRCH && error.raw_os_error() == Some(errno)
        },
        _ => false,
    }
}

pub(super) fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(45)
}

thread_local! {
    static REGISTERED: RefCell<Option<Context>> = const { RefCell::new(None) };
}

pub(super) fn registered() -> Option<Context> {
    REGISTERED.with(|slot| slot.borrow().clone())
}

pub(crate) struct Registration(Option<Context>);

impl Drop for Registration {
    fn drop(&mut self) {
        REGISTERED.with(|slot| slot.replace(self.0.take()));
    }
}

pub(crate) fn register(context: &Context) -> Registration {
    Registration(REGISTERED.with(|slot| slot.replace(Some(context.clone()))))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Operation {
    Observe(WaitStage, libc::pid_t, bool),
    Signal(SignalStep, libc::pid_t, libc::c_int),
    Reap(libc::pid_t),
}

#[derive(Debug)]
pub(super) enum Reply {
    Observe(Result<WaitEvent, i32>),
    Signal(Result<(), i32>),
    Reap(Result<ExitStatus, i32>),
}

#[derive(Clone, Debug)]
pub(crate) struct Context(Arc<Mutex<State>>);

#[derive(Debug)]
struct State {
    trace: Vec<Operation>,
    mode: Mode,
}

#[derive(Debug)]
enum Mode {
    Script(VecDeque<Reply>),
    Real(Box<Real>),
}

#[derive(Debug)]
struct Real {
    guard: ForwardGuard,
    gates: Gates,
    pid: Option<libc::pid_t>,
    wait_released: bool,
    waits: Vec<NativeWait>,
    rescues: Vec<io::Result<Rescue>>,
    observe_fault: Option<(WaitStage, i32)>,
    config: Config,
    initial_pipes: Vec<(RawFd, PipeIdentity)>,
    closed_on_entry: Option<bool>,
    live_on_entry: Option<bool>,
}

#[derive(Debug)]
pub(crate) struct Config {
    pub gated_group: bool,
    pub steps: Vec<SignalStep>,
    pub terminal: NativeExit,
    pub disjoint_group: Option<libc::pid_t>,
    pub pipe_fault: Option<(PipeStage, i32)>,
    pub set_append: bool,
    pub fail_reap_once: bool,
    pub unwind_before_enrollment: bool,
}

impl Config {
    pub fn terminal(exit: NativeExit) -> Self {
        Self {
            gated_group: false,
            steps: vec![SignalStep::FinalGroup],
            terminal: exit,
            disjoint_group: None,
            pipe_fault: None,
            set_append: false,
            fail_reap_once: false,
            unwind_before_enrollment: false,
        }
    }

    pub fn cleanup_live() -> Self {
        Self {
            steps: vec![
                SignalStep::InitialGroup,
                SignalStep::Direct,
                SignalStep::FinalGroup,
            ],
            ..Self::terminal(NativeExit::Signaled(libc::SIGKILL))
        }
    }
}

impl Context {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(super) fn script(replies: impl IntoIterator<Item = Reply>) -> Self {
        Self(Arc::new(Mutex::new(State {
            trace: Vec::new(),
            mode: Mode::Script(replies.into_iter().collect()),
        })))
    }

    pub(crate) fn take_trace(&self) -> Vec<Operation> {
        std::mem::take(&mut self.lock().trace)
    }

    pub(super) fn gated_group(&self) -> bool {
        matches!(&self.lock().mode, Mode::Real(real) if real.config.gated_group)
    }

    pub(crate) fn assert_waits(&self, expected: &[NativeWait], released: bool) {
        let state = self.lock();
        let Mode::Real(real) = &state.mode else {
            unreachable!()
        };
        assert!(real.config.gated_group && real.gates.control.is_some());
        assert_eq!(real.waits, expected);
        assert_eq!(real.wait_released, released);
        assert!(real.rescues.is_empty());
    }

    pub(crate) fn assert_rescued(&self, pid: libc::pid_t) {
        let state = self.lock();
        let Mode::Real(real) = &state.mode else {
            unreachable!()
        };
        assert!(real.gates.control.is_none());
        assert!(real.guard.forwarded.is_empty());
        assert_eq!(real.guard.refusal, Some(GuardRefusal::Step));
        let [Ok(rescue)] = real.rescues.as_slice() else {
            panic!("expected one successful rescue, got {:?}", real.rescues);
        };
        assert!(real.wait_released);
        assert_eq!(rescue.event.pid, pid);
        assert_eq!(rescue.event.code, libc::CLD_EXITED);
        assert_eq!(rescue.event.status, FALLBACK_EXIT);
        assert_eq!(rescue.waited, pid);
        assert!(libc::WIFEXITED(rescue.status));
        assert_eq!(libc::WEXITSTATUS(rescue.status), FALLBACK_EXIT);
        assert_eq!(rescue.after, libc::ECHILD);
    }

    pub(super) fn after_spawn(&self, child: &Child) {
        let pid = child.id() as libc::pid_t;
        let mut state = self.lock();
        let Mode::Real(real) = &mut state.mode else {
            panic!("scripted fixtures must supply their own Child");
        };
        real.pid = Some(pid);
        real.gates.close_child_copies();
        if real.config.unwind_before_enrollment {
            drop(state);
            panic!("injected unwind before enrollment");
        }
        let reported_pid = real.gates.ready_pid();
        let pgid = if real.config.gated_group {
            assert_eq!(reported_pid, pid);
            assert_private_running(pid);
            pid
        } else {
            enroll_live(reported_pid, pid, None)
        };
        assert_ne!(Some(pgid), real.config.disjoint_group);
        real.guard.enroll(
            pid,
            pgid,
            real.config.steps.iter().copied(),
            real.config.terminal,
        );

        if real.config.pipe_fault.is_some() {
            real.initial_pipes = [
                child.stdin.as_ref().unwrap().as_raw_fd(),
                child.stdout.as_ref().unwrap().as_raw_fd(),
                child.stderr.as_ref().unwrap().as_raw_fd(),
            ]
            .into_iter()
            .map(|fd| (fd, pipe_identity(fd).unwrap()))
            .collect();
        }
    }

    pub(super) fn pipe_missing(&self, stage: PipeStage) -> bool {
        matches!(&self.lock().mode,
            Mode::Real(real) if real.config.pipe_fault.is_some_and(|(fault, _)| stage == fault))
    }

    pub(super) fn pipe_flags(&self, stage: PipeStage, fd: RawFd) -> io::Result<()> {
        let state = self.lock();
        let Mode::Real(real) = &state.mode else {
            return Ok(());
        };
        if let Some((fault, error)) = real.config.pipe_fault
            && stage == fault
        {
            return Err(io::Error::from_raw_os_error(error));
        }
        if real.config.set_append
            && stage
                == (PipeStage {
                    stream: PipeStream::Stdout,
                    operation: PipeOperation::GetFlags,
                })
        {
            let flags = descriptor_flags(fd)?;
            // fd is held by the setup call throughout this hook.
            syscall(unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_APPEND) })?;
        }
        Ok(())
    }

    pub(super) fn observe(
        &self,
        stage: WaitStage,
        pid: libc::pid_t,
        blocking: bool,
    ) -> io::Result<Option<NativeExit>> {
        let mut state = self.lock();
        state.trace.push(Operation::Observe(stage, pid, blocking));
        let event = match &mut state.mode {
            Mode::Script(replies) => match replies.pop_front() {
                Some(Reply::Observe(result)) => result.map_err(io::Error::from_raw_os_error),
                _ => Err(io::Error::from_raw_os_error(libc::ECHILD)),
            },
            Mode::Real(real) => {
                if stage == WaitStage::RetirementEntry && !real.initial_pipes.is_empty() {
                    real.closed_on_entry =
                        Some(real.initial_pipes.iter().all(|(fd, identity)| {
                            pipe_identity(*fd).ok().as_ref() != Some(identity)
                        }));
                }
                assert_eq!(real.pid, Some(pid));
                if real
                    .observe_fault
                    .is_some_and(|(target, _)| target == stage)
                {
                    let (_, errno) = real.observe_fault.take().unwrap();
                    // Even simulated loss leaves the independent fixture
                    // responsible for its real child after owner Drop.
                    return Err(io::Error::from_raw_os_error(errno));
                }
                let event = wait_event(pid, blocking);
                if real.config.gated_group {
                    real.waits.push(NativeWait::Observe(
                        stage,
                        pid,
                        event
                            .as_ref()
                            .map_err(errno)
                            .and_then(|e| e.checked_exit(pid)),
                    ));
                }
                if stage == WaitStage::RetirementEntry && !real.initial_pipes.is_empty() {
                    real.live_on_entry = Some(event.as_ref().is_ok_and(|event| event.empty()));
                }
                if event
                    .as_ref()
                    .is_err_and(|error| error.raw_os_error() == Some(libc::ECHILD))
                {
                    real.wait_released = true;
                }
                event
            },
        }?;
        event.terminal_exit(pid)
    }

    pub(super) fn reap(&self, child: &mut Child) -> io::Result<ExitStatus> {
        let mut state = self.lock();
        state.trace.push(Operation::Reap(child.id() as libc::pid_t));
        match &mut state.mode {
            Mode::Script(replies) => match replies.pop_front() {
                Some(Reply::Reap(result)) => result.map_err(io::Error::from_raw_os_error),
                _ => Err(io::Error::from_raw_os_error(libc::ECHILD)),
            },
            Mode::Real(real) => {
                if std::mem::take(&mut real.config.fail_reap_once) {
                    return Err(io::Error::from_raw_os_error(libc::EIO));
                }
                let status = child.wait();
                if real.config.gated_group {
                    real.waits.push(NativeWait::Reap(
                        child.id() as libc::pid_t,
                        status.as_ref().copied().map_err(errno),
                    ));
                }
                real.wait_released = status.is_ok()
                    || status
                        .as_ref()
                        .is_err_and(|error| error.raw_os_error() == Some(libc::ECHILD));
                status
            },
        }
    }
}

pub(super) fn send_signal(
    fixture: Option<&Context>,
    step: SignalStep,
    selector: libc::pid_t,
    signal: libc::c_int,
) -> io::Result<()> {
    let Some(fixture) = fixture else {
        return Err(io::Error::other("no registered supervisor fixture"));
    };
    let mut state = fixture.lock();
    state.trace.push(Operation::Signal(step, selector, signal));
    match &mut state.mode {
        Mode::Script(replies) => match replies.pop_front() {
            Some(Reply::Signal(result)) => result.map_err(io::Error::from_raw_os_error),
            _ => Err(io::Error::other("unexpected scripted signal")),
        },
        Mode::Real(real) => real.guard.dispatch(
            step,
            selector,
            signal,
            |pid| {
                if !real.config.gated_group {
                    return retry_interrupted(|| wait_event(pid, false));
                }
                if real.wait_released || real.pid != Some(pid) {
                    return Err(io::Error::from_raw_os_error(libc::ECHILD));
                }
                let event = peek(pid, probe_bound())?;
                let exit = event
                    .checked_exit(pid)
                    .map_err(io::Error::from_raw_os_error)?;
                // Only the direct attempt may race the initial group signal.
                if (step == SignalStep::InitialGroup && exit.is_some())
                    || exit.is_some_and(|exit| exit != real.config.terminal)
                {
                    return Err(io::Error::other("unexpected child state before signal"));
                }
                Ok(event)
            },
            native_signal,
        ),
    }
}

#[derive(Debug, Default)]
pub(crate) struct ForwardGuard {
    enrollment: Option<Enrollment>,
    pub refusal: Option<GuardRefusal>,
    pub forwarded: Vec<Forwarded>,
    pub live_member: Option<libc::pid_t>,
}

#[derive(Debug)]
struct Enrollment {
    pid: libc::pid_t,
    group: libc::pid_t,
    steps: VecDeque<SignalStep>,
    terminal: NativeExit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GuardRefusal {
    Unenrolled,
    Step,
    Selector,
    Signal,
    Reservation,
    Member,
}

#[derive(Debug)]
pub(crate) struct Forwarded {
    pub step: SignalStep,
    pub selector: libc::pid_t,
    pub witness: WaitEvent,
    pub error: Option<i32>,
}

impl ForwardGuard {
    pub fn enroll(
        &mut self,
        pid: libc::pid_t,
        group: libc::pid_t,
        steps: impl IntoIterator<Item = SignalStep>,
        terminal: NativeExit,
    ) {
        self.enrollment = Some(Enrollment {
            pid,
            group,
            steps: steps.into_iter().collect(),
            terminal,
        });
    }

    pub fn dispatch(
        &mut self,
        step: SignalStep,
        selector: libc::pid_t,
        signal: libc::c_int,
        mut probe: impl FnMut(libc::pid_t) -> io::Result<WaitEvent>,
        forward: impl FnOnce(libc::pid_t, libc::c_int) -> io::Result<()>,
    ) -> io::Result<()> {
        let checked = self.check(step, selector, signal, &mut probe);
        let witness = match checked {
            Ok(witness) => witness,
            Err(reason) => {
                self.refusal.get_or_insert(reason);
                return Err(io::Error::other(format!(
                    "fixture refused cleanup signal: {reason:?}"
                )));
            },
        };
        // Nothing between the independent WNOWAIT check and dispatch reaps the child.
        let result = forward(selector, signal);
        if let Some(enrollment) = &mut self.enrollment {
            enrollment.steps.pop_front();
        }
        self.forwarded.push(Forwarded {
            step,
            selector,
            witness,
            error: result.as_ref().err().and_then(io::Error::raw_os_error),
        });
        result
    }

    fn check(
        &self,
        step: SignalStep,
        selector: libc::pid_t,
        signal: libc::c_int,
        probe: &mut impl FnMut(libc::pid_t) -> io::Result<WaitEvent>,
    ) -> Result<WaitEvent, GuardRefusal> {
        if let Some(refusal) = self.refusal {
            return Err(refusal);
        }
        let enrollment = self.enrollment.as_ref().ok_or(GuardRefusal::Unenrolled)?;
        if enrollment.pid <= 1 || enrollment.group <= 1 {
            return Err(GuardRefusal::Unenrolled);
        }
        if enrollment.steps.front() != Some(&step) {
            return Err(GuardRefusal::Step);
        }
        let expected = match step {
            SignalStep::Direct => enrollment.pid,
            SignalStep::InitialGroup | SignalStep::FinalGroup => -enrollment.group,
        };
        if matches!(selector, -1..=1) || selector != expected {
            return Err(GuardRefusal::Selector);
        }
        if signal != libc::SIGKILL {
            return Err(GuardRefusal::Signal);
        }
        if step == SignalStep::FinalGroup
            && let Some(member) = self.live_member
            && !probe(member).is_ok_and(WaitEvent::empty)
        {
            return Err(GuardRefusal::Member);
        }
        let witness = probe(enrollment.pid).map_err(|_| GuardRefusal::Reservation)?;
        if step != SignalStep::FinalGroup && witness.empty() {
            return Ok(witness);
        }
        if witness
            .checked_exit(enrollment.pid)
            .ok()
            .flatten()
            .is_some_and(|exit| step != SignalStep::FinalGroup || exit == enrollment.terminal)
        {
            return Ok(witness);
        }
        Err(GuardRefusal::Reservation)
    }
}

// Results alongside the operation trace, captured before the supervisor
// interprets a wait or builds its retirement report.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NativeWait {
    Observe(WaitStage, libc::pid_t, Result<Option<NativeExit>, i32>),
    Reap(libc::pid_t, Result<ExitStatus, i32>),
}

fn errno(error: &io::Error) -> i32 {
    error.raw_os_error().unwrap_or(-1)
}

impl WaitEvent {
    fn checked_exit(self, pid: libc::pid_t) -> Result<Option<NativeExit>, i32> {
        match self.code {
            0 if self.pid == 0 && self.status == 0 => Ok(None),
            libc::CLD_EXITED if self.pid == pid => Ok(Some(NativeExit::Exited(self.status))),
            libc::CLD_KILLED | libc::CLD_DUMPED if self.pid == pid => {
                Ok(Some(NativeExit::Signaled(self.status)))
            },
            _ => Err(libc::EINVAL),
        }
    }

    fn empty(self) -> bool {
        self.pid == 0 && self.code == 0
    }
}

fn probe_bound() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

// Keep the exchange fixture's oracle independent of wait_event and its
// decoder. Only the supervisor can consume while it owns the direct child.
fn peek(pid: libc::pid_t, until: Instant) -> io::Result<WaitEvent> {
    if pid <= 1 {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    while Instant::now() < until {
        // Some kernels leave the no-event record untouched. Clear it on
        // every attempt, including after EINTR.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if info.si_signo == 0 && info.si_code == 0 {
            return Ok(WaitEvent {
                pid: 0,
                code: 0,
                status: 0,
            });
        }
        if info.si_signo != libc::SIGCHLD {
            return Err(io::Error::other("expected SIGCHLD"));
        }
        // SIGCHLD selects the child fields in siginfo.
        let event = WaitEvent {
            pid: unsafe { info.si_pid() },
            code: info.si_code,
            status: unsafe { info.si_status() },
        };
        if event
            .checked_exit(pid)
            .map_err(io::Error::from_raw_os_error)?
            .is_none()
        {
            return Err(io::Error::other("empty SIGCHLD record"));
        }
        return Ok(event);
    }
    Err(io::ErrorKind::TimedOut.into())
}

pub(crate) fn assert_private_running(pid: libc::pid_t) {
    assert!(pid > 1);
    assert_eq!(unsafe { libc::getpgid(pid) }, pid);
    assert_ne!(unsafe { libc::getpgrp() }, pid);
    assert!(peek(pid, probe_bound()).unwrap().empty());
}

pub(crate) fn assert_consumed(pid: libc::pid_t) {
    assert_eq!(
        peek(pid, probe_bound()).unwrap_err().raw_os_error(),
        Some(libc::ECHILD)
    );
}

fn reserved_exit(pid: libc::pid_t, until: Instant) -> io::Result<WaitEvent> {
    loop {
        let event = peek(pid, until)?;
        if !event.empty() {
            return Ok(event);
        }
        std::thread::yield_now();
    }
}

pub(crate) fn assert_reserved_exit(pid: libc::pid_t, code: i32) {
    let event = reserved_exit(pid, probe_bound()).unwrap();
    assert_eq!(
        (event.pid, event.code, event.status),
        (pid, libc::CLD_EXITED, code)
    );
}

#[derive(Debug)]
struct Rescue {
    event: WaitEvent,
    waited: libc::pid_t,
    status: i32,
    after: i32,
}

// Called only after owner unwind and closure of both control writers.
// Consume even an unexpected verified exit, retaining both results for
// the outer assertion. Never panic from Drop on a wait failure.
fn rescue(pid: libc::pid_t, released: &mut bool) -> io::Result<Rescue> {
    let until = probe_bound();
    let event = reserved_exit(pid, until)?;
    while Instant::now() < until {
        let mut status = 0;
        match syscall(unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) }) {
            Ok(0) => std::thread::yield_now(),
            Ok(waited) if waited == pid => {
                *released = true;
                let after = match peek(pid, until) {
                    Err(error) => error.raw_os_error().ok_or(error)?,
                    Ok(_) => return Err(io::Error::other("child still waitable after rescue")),
                };
                return Ok(Rescue {
                    event,
                    waited,
                    status,
                    after,
                });
            },
            Ok(_) => return Err(io::Error::other("rescue returned the wrong PID")),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::ErrorKind::TimedOut.into())
}

#[derive(Debug, PartialEq, Eq)]
struct PipeIdentity {
    device: libc::dev_t,
    inode: libc::ino_t,
    mode: libc::mode_t,
}

fn pipe_identity(fd: RawFd) -> io::Result<PipeIdentity> {
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    syscall(unsafe { libc::fstat(fd, &mut stat) })?;
    Ok(PipeIdentity {
        device: stat.st_dev,
        inode: stat.st_ino,
        mode: stat.st_mode,
    })
}

pub(super) fn descriptor_flags(fd: RawFd) -> io::Result<libc::c_int> {
    syscall(unsafe { libc::fcntl(fd, libc::F_GETFL) })
}

fn poll_read(fd: RawFd, deadline: Instant) -> io::Result<()> {
    let mut descriptor = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "waiting for fixture descriptor",
            ));
        }
        // This waits for input or EOF so early fixture exit is detected as well.
        match syscall(unsafe {
            libc::poll(&mut descriptor, 1, remaining.as_millis().max(1) as i32)
        }) {
            Ok(0) => continue,
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

pub(crate) fn read_exact_until(
    reader: &mut (impl Read + AsRawFd),
    mut buf: &mut [u8],
    deadline: Instant,
) -> io::Result<()> {
    while !buf.is_empty() {
        poll_read(reader.as_raw_fd(), deadline)?;
        match reader.read(buf) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "fixture closed its pipe",
                ))
            },
            Ok(count) => buf = &mut buf[count..],
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {},
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[derive(Debug)]
struct Gates {
    ready: PipeReader,
    control: Option<PipeWriter>,
    child_fds: Option<(OwnedFd, OwnedFd)>,
    deadline: Instant,
}

impl Gates {
    fn arm(command: &mut Command, deadline: Instant) -> Self {
        Self::arm_with_dev_fd(command, deadline, Path::new("/dev/fd"))
    }

    fn arm_with_dev_fd(command: &mut Command, deadline: Instant, dev_fd: &Path) -> Self {
        let (child_control, control) = io::pipe().unwrap();
        let (ready, child_ready) = io::pipe().unwrap();
        let child_fds = (
            duplicate_high(&child_control).unwrap(),
            duplicate_high(&child_ready).unwrap(),
        );
        let control_fd = child_fds.0.as_raw_fd();
        let ready_fd = child_fds.1.as_raw_fd();
        // A Linux build namespace can mount procfs without the /dev/fd alias.
        let proc_fd = Path::new(PROC_SELF_FD);
        let fd_directory = if cfg!(target_os = "linux") && !dev_fd.is_dir() && proc_fd.is_dir() {
            proc_fd
        } else {
            dev_fd
        };
        command
            .env(
                "YINZ_TEST_RUNNER_CONTROL_PATH",
                fd_directory.join(control_fd.to_string()),
            )
            .env(
                "YINZ_TEST_RUNNER_READY_PATH",
                fd_directory.join(ready_fd.to_string()),
            );
        // Gates reserve both descriptors until spawn returns. Clearing
        // CLOEXEC in the child keeps their numbers and leaves Rust's own
        // spawn descriptors and the parent gate ends alone.
        unsafe {
            command.pre_exec(move || {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = libc::SIG_DFL;
                syscall(libc::sigemptyset(&mut action.sa_mask))?;
                syscall(libc::sigaction(
                    libc::SIGALRM,
                    &action,
                    std::ptr::null_mut(),
                ))?;
                let mut set: libc::sigset_t = std::mem::zeroed();
                syscall(libc::sigemptyset(&mut set))?;
                syscall(libc::sigaddset(&mut set, libc::SIGALRM))?;
                let blocked = libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
                if blocked != 0 {
                    return Err(io::Error::from_raw_os_error(blocked));
                }
                libc::alarm(90);
                syscall(libc::fcntl(control_fd, libc::F_SETFD, 0))?;
                syscall(libc::fcntl(ready_fd, libc::F_SETFD, 0))?;
                Ok(())
            });
        }
        Self {
            ready,
            control: Some(control),
            child_fds: Some(child_fds),
            deadline,
        }
    }

    fn close_child_copies(&mut self) {
        self.child_fds.take();
    }

    fn ready_pid(&mut self) -> libc::pid_t {
        let mut bytes = Vec::new();
        for _ in 0..20 {
            let mut byte = [0];
            read_exact_until(&mut self.ready, &mut byte, self.deadline)
                .expect("receive the fixture's independently reported PID");
            if byte == *b"\n" {
                return std::str::from_utf8(&bytes).unwrap().parse().unwrap();
            }
            bytes.push(byte[0]);
        }
        panic!("invalid fixture PID: {bytes:?}");
    }

    fn request(&mut self, message: &[u8]) {
        self.control.as_mut().unwrap().write_all(message).unwrap();
    }

    fn end(&mut self) {
        self.control.take();
    }
}

fn duplicate_high(fd: &impl AsRawFd) -> io::Result<OwnedFd> {
    let fd = syscall(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) })?;
    // F_DUPFD_CLOEXEC returned a fresh descriptor owned by this process.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn enroll_live(
    reported: libc::pid_t,
    actual: libc::pid_t,
    group: Option<libc::pid_t>,
) -> libc::pid_t {
    assert!(reported > 1 && reported == actual);
    assert!(retry_interrupted(|| wait_event(reported, false))
        .unwrap()
        .empty());
    // This query independently verifies fixture placement while still gated.
    let observed = syscall(unsafe { libc::getpgid(reported) }).unwrap();
    assert_eq!(observed, group.unwrap_or(reported));
    assert_ne!(observed, unsafe { libc::getpgrp() });
    observed
}

pub(crate) fn await_terminal(pid: libc::pid_t, deadline: Instant) -> io::Result<NativeExit> {
    // waitid has no portable bounded WNOWAIT block. Poll the actual kernel
    // state on the calling thread without introducing a second waiter.
    loop {
        if let Some(exit) = retry_interrupted(|| wait_event(pid, false))?.terminal_exit(pid)? {
            return Ok(exit);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "waiting for fixture exit",
            ));
        }
        std::thread::yield_now();
    }
}

pub(crate) fn assert_reaped(pid: libc::pid_t) {
    assert_eq!(
        wait_event(pid, false).unwrap_err().raw_os_error(),
        Some(libc::ECHILD)
    );
}

/// Owns the independent gates for a supervised fixture. Declare it before the
/// supervisor so fallback runs after the exclusive owner has unwound.
pub(crate) struct Fixture {
    pub context: Context,
}

impl Fixture {
    pub fn arm(command: &mut Command, deadline: Instant, config: Config) -> Self {
        let gates = Gates::arm(command, deadline);
        Self {
            context: Context(Arc::new(Mutex::new(State {
                trace: Vec::new(),
                mode: Mode::Real(Box::new(Real {
                    guard: ForwardGuard::default(),
                    gates,
                    pid: None,
                    wait_released: false,
                    waits: Vec::new(),
                    rescues: Vec::new(),
                    observe_fault: None,
                    config,
                    initial_pipes: Vec::new(),
                    closed_on_entry: None,
                    live_on_entry: None,
                })),
            }))),
        }
    }

    fn with_real<T>(&self, access: impl FnOnce(&mut Real) -> T) -> T {
        let mut state = self.context.lock();
        let Mode::Real(real) = &mut state.mode else {
            unreachable!()
        };
        access(real)
    }

    pub fn pid(&self) -> libc::pid_t {
        self.with_real(|real| real.pid.unwrap())
    }

    pub fn fail_observe(&self, stage: WaitStage, errno: i32) {
        self.with_real(|real| assert!(real.observe_fault.replace((stage, errno)).is_none()));
    }

    pub fn fault_spent(&self) {
        self.with_real(|real| assert!(real.observe_fault.is_none()));
    }

    pub fn gates(&self) -> (PipeWriter, PipeReader) {
        self.with_real(|real| {
            (
                real.gates.control.as_ref().unwrap().try_clone().unwrap(),
                real.gates.ready.try_clone().unwrap(),
            )
        })
    }

    pub fn request_exit(&self) {
        self.with_real(|real| real.gates.request(b"exit\n"));
    }

    pub fn assert_unenrolled_live(&self) {
        self.with_real(|real| {
            let reported = real.gates.ready_pid();
            enroll_live(reported, real.pid.unwrap(), None);
            assert!(real.guard.enrollment.is_none());
        });
    }

    pub fn require_live_member(&self, member: libc::pid_t) {
        self.with_real(|real| real.guard.live_member = Some(member));
    }

    pub fn check_guard<T>(&self, check: impl FnOnce(&ForwardGuard) -> T) -> T {
        self.with_real(|real| check(&real.guard))
    }

    pub fn assert_pipes_closed_while_live(&self) {
        self.with_real(|real| {
            assert_eq!(real.closed_on_entry, Some(true));
            assert_eq!(real.live_on_entry, Some(true));
        });
    }

    // Only used after the exclusive ProcessSupervisor has gone away.
    pub fn fallback_reap(&self) -> io::Result<Option<ExitStatus>> {
        self.with_real(|real| {
            real.gates.end();
            let Some(pid) = real.pid.filter(|_| !real.wait_released) else {
                return Ok(None);
            };
            await_terminal(pid, Instant::now() + Duration::from_secs(3))?;
            let mut status = 0;
            // The actual owner is gone, and the kernel still holds the child.
            let reaped =
                retry_interrupted(|| syscall(unsafe { libc::waitpid(pid, &mut status, 0) }))?;
            if reaped != pid {
                return Err(io::Error::other("fixture wait returned a different PID"));
            }
            real.wait_released = true;
            use std::os::unix::process::ExitStatusExt;
            Ok(Some(ExitStatus::from_raw(status)))
        })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if self.context.gated_group() {
            self.with_real(|real| {
                real.gates.end();
                if let Some(pid) = real.pid.filter(|_| !real.wait_released) {
                    let result = rescue(pid, &mut real.wait_released);
                    real.rescues.push(result);
                }
            });
            return;
        }
        let _ = self.fallback_reap();
    }
}

pub(crate) struct Independent {
    child: Child,
    gates: Gates,
    reaped: bool,
}

impl Independent {
    pub fn spawn(path: &Path, group: Option<libc::pid_t>, deadline: Instant) -> io::Result<Self> {
        let mut command = Command::new(path);
        let gates = Gates::arm(&mut command, deadline);
        Self::spawn_armed(command, group, gates)
    }

    pub fn bounded_member(
        path: &Path,
        group: libc::pid_t,
        deadline: Instant,
        seconds: u32,
    ) -> io::Result<Self> {
        let mut command = Command::new(path);
        let gates = Gates::arm(&mut command, deadline);
        // Gates has already reset and unblocked SIGALRM.
        unsafe {
            command.pre_exec(move || {
                libc::alarm(seconds);
                Ok(())
            });
        }
        Self::spawn_armed(command, Some(group), gates)
    }

    fn spawn_armed(
        mut command: Command,
        group: Option<libc::pid_t>,
        gates: Gates,
    ) -> io::Result<Self> {
        let child = command
            .process_group(group.unwrap_or(0))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let mut fixture = Self {
            child,
            gates,
            reaped: false,
        };
        fixture.gates.close_child_copies();
        let reported = fixture.gates.ready_pid();
        enroll_live(reported, fixture.pid(), group);
        Ok(fixture)
    }

    pub fn pid(&self) -> libc::pid_t {
        self.child.id() as libc::pid_t
    }

    pub fn ping(&mut self) {
        self.gates.request(b"ping\n");
        let mut reply = [0; 5];
        read_exact_until(&mut self.gates.ready, &mut reply, self.gates.deadline).unwrap();
        assert_eq!(&reply, b"pong\n");
    }

    pub fn request_exit(&mut self) {
        self.gates.request(b"exit\n");
    }

    pub fn reap(&mut self) -> ExitStatus {
        await_terminal(self.pid(), self.gates.deadline).unwrap();
        let status = self.child.wait().unwrap();
        self.reaped = true;
        status
    }
}

impl Drop for Independent {
    fn drop(&mut self) {
        self.gates.end();
        if !self.reaped
            && await_terminal(self.pid(), Instant::now() + Duration::from_secs(3)).is_ok()
        {
            let _ = self.child.wait();
        }
    }
}

#[test]
fn gate_opens_inherited_pipe_ends() {
    let directory = tempfile::tempdir().unwrap();
    let script = directory.path().join("runner fixture.sh");
    yinz_test_support::write_warm_script(&script, &format!("{READY}\n{GATE_LOOP}"));
    let mut command = Command::new(script);
    // Force the fallback where procfs supplies it and exercise the preferred
    // descriptor directory on other setups.
    let dev_fd = if cfg!(target_os = "linux") && Path::new(PROC_SELF_FD).is_dir() {
        directory.path().join("missing-fd")
    } else {
        Path::new("/dev/fd").to_path_buf()
    };
    let gates = Gates::arm_with_dev_fd(&mut command, deadline(), &dev_fd);
    // /dev/fd can still exist on this host. A hard-coded path would make
    // the child succeed even though the simulated namespace lacks it.
    if cfg!(target_os = "linux") && !dev_fd.is_dir() {
        for key in [
            "YINZ_TEST_RUNNER_CONTROL_PATH",
            "YINZ_TEST_RUNNER_READY_PATH",
        ] {
            let path = command
                .get_envs()
                .find(|(name, _)| *name == key)
                .and_then(|(_, value)| value)
                .expect("gate descriptor path");
            assert_eq!(Path::new(path).parent(), Some(Path::new(PROC_SELF_FD)));
        }
    }
    let mut fixture = Independent::spawn_armed(command, None, gates).unwrap();
    fixture.ping();
    fixture.request_exit();
    assert_eq!(fixture.reap().code(), Some(EXIT));
    assert_reaped(fixture.pid());
}

pub(crate) fn assert_running(pid: libc::pid_t) {
    assert!(retry_interrupted(|| wait_event(pid, false))
        .unwrap()
        .empty());
}
