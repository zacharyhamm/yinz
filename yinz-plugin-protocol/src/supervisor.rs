//! Exclusive ownership of a runner child and its original process group.
//!
//! Enable `process-supervisor` on Linux or macOS. The caller must give the
//! supervisor sole wait authority. Broad waiters, automatic SIGCHLD reaping,
//! and command hooks that defeat process group setup invalidate that contract.
//! The group signals reach signalable members still in the original group at
//! the time of each attempt. Retirement can block after an accepted direct
//! SIGKILL while the kernel delivers termination. Drop is best effort.

use nix::fcntl::{fcntl, FcntlArg, OFlag};
use nix::sys::signal::{kill, Signal};
use std::fmt;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::Arc;

/// The runner's parent-side pipes, each set to nonblocking mode.
///
/// The caller controls their lifetimes independently of the supervisor,
/// including when to close stdin and whether to drain output after retirement.
#[derive(Debug)]
pub struct RunnerPipes {
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
    pub stderr: ChildStderr,
}

/// A newly spawned runner and the separate transport handles.
#[derive(Debug)]
pub struct SpawnedRunner {
    pub supervisor: ProcessSupervisor,
    pub pipes: RunnerPipes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PipeStream {
    Stdin,
    Stdout,
    Stderr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PipeOperation {
    Take,
    GetFlags,
    SetFlags,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PipeStage {
    pub stream: PipeStream,
    pub operation: PipeOperation,
}

#[derive(Debug)]
#[must_use]
pub enum SetupError {
    Spawn(io::Error),
    Pipe(Box<PipeSetupError>),
}

/// The initiating pipe error and the outcome of retiring the child separately.
#[derive(Debug)]
pub struct PipeSetupError {
    pub stage: PipeStage,
    pub source: io::Error,
    pub cleanup: Retirement,
    /// Present while retirement still owns the child and can be retried.
    /// Dropping this value attempts best-effort retirement.
    pub pending: Option<CleanupOwner>,
}

impl fmt::Display for SetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn(error) => write!(f, "could not spawn runner: {error}"),
            Self::Pipe(error) => write!(
                f,
                "could not set up runner {:?} ({:?}): {}",
                error.stage.stream, error.stage.operation, error.source
            ),
        }
    }
}

impl std::error::Error for SetupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(match self {
            Self::Spawn(error) => error,
            Self::Pipe(error) => &error.source,
        })
    }
}

/// Retry access to a child whose pipe setup failed.
#[derive(Debug)]
#[must_use]
pub struct CleanupOwner(ProcessSupervisor);

impl CleanupOwner {
    pub fn retry(&mut self) -> Retirement {
        self.0.retire()
    }
}

/// The terminal event reported by the non-reaping native wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeExit {
    Exited(i32),
    Signaled(i32),
}

/// Timing of the first observation relative to cleanup attempts. This conveys
/// when the event was learned, independent of what caused the exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObservationPhase {
    BeforeSignalAttempt,
    AfterSignalAttempt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExitObservation {
    pub exit: NativeExit,
    pub phase: ObservationPhase,
}

#[derive(Clone, Debug)]
pub enum ProcessStatus {
    Running,
    Exited(ExitObservation),
    /// Retirement is complete, including loss of wait authority.
    Retired(Retirement),
}

#[derive(Clone, Debug, Default)]
pub enum SignalOutcome {
    #[default]
    Skipped,
    Sent,
    /// The native signal attempt returned ESRCH.
    Missing,
    Failed(Arc<io::Error>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitStage {
    Status,
    RetirementEntry,
    Confirmation,
    Reap,
}

#[derive(Clone, Debug)]
pub struct WaitFailure {
    pub stage: WaitStage,
    pub error: Arc<io::Error>,
}

#[derive(Clone, Debug, Default)]
pub enum Confirmation {
    #[default]
    Skipped,
    Unconfirmed,
    Exited,
    Failed(Arc<io::Error>),
}

#[derive(Clone, Debug)]
pub enum PendingReason {
    ExitUnconfirmed,
    Wait(WaitFailure),
}

#[derive(Clone, Debug)]
pub enum RetirementOutcome {
    Pending(PendingReason),
    Reaped(ExitStatus),
    /// The native wait returned ECHILD. Numeric selectors are now unusable.
    Lost(WaitFailure),
}

/// A snapshot of cleanup progress. Signal outcomes give the most recent
/// attempt at each stage. The first terminal observation stays fixed even
/// when its timing or status differs from the consuming wait result.
#[derive(Clone, Debug)]
#[must_use]
pub struct Retirement {
    pub observation: Option<ExitObservation>,
    pub initial_group: SignalOutcome,
    pub direct: SignalOutcome,
    pub confirmation: Confirmation,
    pub final_group: SignalOutcome,
    pub outcome: RetirementOutcome,
}

#[derive(Debug)]
enum Progress {
    Owned,
    ReapPending { nonblocking: bool },
    Finished(RetirementOutcome),
}

/// The exclusive cleanup owner. Status, retirement and Drop serialize their
/// native operations through this instance. The actual Child and group
/// selectors stay private throughout setup, normal usage and recovery.
#[derive(Debug)]
#[must_use]
pub struct ProcessSupervisor {
    child: Child,
    original_group: libc::pid_t,
    progress: Progress,
    pub(crate) attached: bool,
    #[cfg(feature = "test-support")]
    pub(crate) observer: Option<Arc<dyn NativeObserver>>,
    attempted_signal: bool,
    observation: Option<ExitObservation>,
    initial_group: SignalOutcome,
    direct: SignalOutcome,
    confirmation: Confirmation,
    final_group: SignalOutcome,
    #[cfg(test)]
    fixture: Option<fixture::Context>,
}

impl ProcessSupervisor {
    /// Spawn the supplied command in a new process group with piped standard
    /// streams. On partial setup failure the owner closes all three parent
    /// ends before retirement and returns the initiating error with cleanup
    /// progress.
    pub fn spawn(mut command: Command) -> Result<SpawnedRunner, SetupError> {
        #[cfg(test)]
        let fixture = fixture::registered();
        #[cfg(not(test))]
        command.process_group(0);
        // The opt-in exchange worker creates its group only after arming
        // its lifetime bound. std's group setter runs before pre_exec.
        #[cfg(test)]
        if !fixture.as_ref().is_some_and(fixture::Context::gated_group) {
            command.process_group(0);
        }
        Self::acquire(
            command,
            Command::spawn,
            #[cfg(test)]
            fixture,
            #[cfg(feature = "test-support")]
            |_| None,
        )
    }

    pub(crate) fn acquire(
        mut command: Command,
        spawn: impl FnOnce(&mut Command) -> io::Result<Child>,
        #[cfg(test)] fixture: Option<fixture::Context>,
        #[cfg(feature = "test-support")] observer: impl FnOnce(u32) -> Option<Arc<dyn NativeObserver>>,
    ) -> Result<SpawnedRunner, SetupError> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = spawn(&mut command).map_err(SetupError::Spawn)?;
        // A command can own descriptors meant only for its child.
        drop(command);
        let mut supervisor = Self {
            // On Unix Child::id comes from the positive pid_t returned by spawn.
            original_group: child.id() as libc::pid_t,
            child,
            progress: Progress::Owned,
            attached: false,
            #[cfg(feature = "test-support")]
            observer: None,
            attempted_signal: false,
            observation: None,
            initial_group: SignalOutcome::Skipped,
            direct: SignalOutcome::Skipped,
            confirmation: Confirmation::Skipped,
            final_group: SignalOutcome::Skipped,
            #[cfg(test)]
            fixture,
        };

        #[cfg(test)]
        if let Some(fixture) = &supervisor.fixture {
            fixture.after_spawn(&supervisor.child);
        }

        #[cfg(feature = "test-support")]
        {
            supervisor.observer = observer(supervisor.child.id());
            if let Some(o) = &supervisor.observer {
                o.acquired(supervisor.child.id());
            }
        }
        match supervisor.take_pipes() {
            Ok(pipes) => Ok(SpawnedRunner { supervisor, pipes }),
            Err((stage, source)) => {
                // Locally acquired ends have already unwound from take_pipes.
                supervisor.close_attached_pipes();
                let cleanup = supervisor.retire();
                let pending = if matches!(cleanup.outcome, RetirementOutcome::Pending(_)) {
                    Some(CleanupOwner(supervisor))
                } else {
                    None
                };
                Err(SetupError::Pipe(Box::new(PipeSetupError {
                    stage,
                    source,
                    cleanup,
                    pending,
                })))
            },
        }
    }

    /// Observe a terminal event without consuming the wait reservation.
    /// An already completed retirement returns its stored outcome without
    /// performing any further native operations.
    pub fn status(&mut self) -> io::Result<ProcessStatus> {
        if let Progress::Finished(outcome) = &self.progress {
            return Ok(ProcessStatus::Retired(self.report(outcome.clone())));
        }
        match self.observe(WaitStage::Status, false) {
            Ok(_) => Ok(self
                .observation
                .map_or(ProcessStatus::Running, ProcessStatus::Exited)),
            Err(error) if error.raw_os_error() == Some(libc::ECHILD) => Ok(ProcessStatus::Retired(
                self.wait_failed(WaitStage::Status, error),
            )),
            Err(error) => Err(error),
        }
    }

    /// Confirm termination, attempt the last saved-group signal while the
    /// direct child's identity is held, and then reap that child. A pending
    /// reap resumes at the consuming wait. Reaped and lost outcomes are final.
    pub fn retire(&mut self) -> Retirement {
        match self.retire_inner() {
            Ok(report) => report,
            Err((stage, error)) => self.wait_failed(stage, error),
        }
    }

    // Attached callers need the initiating error by value, including ECHILD.
    // Only the separate Lost report needs a copy of that errno.
    pub(crate) fn attached_status(&mut self) -> io::Result<Option<ExitStatus>> {
        let result = match &self.progress {
            Progress::Finished(outcome) => Ok(self.report(outcome.clone())),
            Progress::ReapPending { .. } => self.retire_inner(),
            Progress::Owned => match self.observe(WaitStage::Status, false) {
                Ok(None) => return Ok(None),
                Ok(Some(_)) => self.retire_inner(),
                Err(error) => Err((WaitStage::Status, error)),
            },
        };
        #[cfg(feature = "test-support")]
        if let Some(observer) = &self.observer
            && let Ok(report) = &result
        {
            observer.outcome(report);
        }
        match result {
            Ok(report) => match report.outcome {
                RetirementOutcome::Reaped(status) => Ok(Some(status)),
                RetirementOutcome::Lost(_) => Err(io::Error::from_raw_os_error(libc::ECHILD)),
                RetirementOutcome::Pending(_) => Err(io::ErrorKind::WouldBlock.into()),
            },
            Err((stage, error)) => {
                if error.raw_os_error() == Some(libc::ECHILD) {
                    let _lost = self.wait_failed(stage, io::Error::from_raw_os_error(libc::ECHILD));
                    #[cfg(feature = "test-support")]
                    if let Some(observer) = &self.observer {
                        observer.outcome(&_lost);
                    }
                } else if stage == WaitStage::Reap {
                    #[cfg(feature = "test-support")]
                    if let Some(observer) = &self.observer {
                        observer.reap_pending();
                    }
                }
                Err(error)
            },
        }
    }

    fn retire_inner(&mut self) -> Result<Retirement, (WaitStage, io::Error)> {
        match &self.progress {
            Progress::Finished(outcome) => return Ok(self.report(outcome.clone())),
            Progress::ReapPending { nonblocking } => return self.reap(*nonblocking),
            Progress::Owned => {},
        }
        let natural = self
            .observe(WaitStage::RetirementEntry, false)
            .map_err(|error| (WaitStage::RetirementEntry, error))?
            .is_some();
        if !natural {
            #[cfg(feature = "test-support")]
            if let Some(observer) = &self.observer
                && observer.suppress_pair(&mut self.child)
            {
                // Qualified Ordered rescue exercises the blocking Child wait itself.
                return self.reap(false);
            }
            self.initial_group = self.signal(SignalStep::InitialGroup);
            self.direct = self.signal(SignalStep::Direct);
            let blocking = matches!(self.direct, SignalOutcome::Sent);
            if self
                .observe(WaitStage::Confirmation, blocking)
                .map_err(|error| (WaitStage::Confirmation, error))?
                .is_none()
            {
                self.confirmation = Confirmation::Unconfirmed;
                return Ok(self.report(RetirementOutcome::Pending(PendingReason::ExitUnconfirmed)));
            }
        }
        self.confirmation = Confirmation::Exited;
        self.final_group = self.signal(SignalStep::FinalGroup);
        let nonblocking = self.attached
            && natural
            && matches!(
                self.observation,
                Some(ExitObservation {
                    phase: ObservationPhase::BeforeSignalAttempt,
                    ..
                })
            );
        self.progress = Progress::ReapPending { nonblocking };
        self.reap(nonblocking)
    }

    fn take_pipes(&mut self) -> Result<RunnerPipes, (PipeStage, io::Error)> {
        let stdin = Self::take_pipe(
            &mut self.child.stdin,
            PipeStream::Stdin,
            #[cfg(test)]
            self.fixture.as_ref(),
            #[cfg(feature = "test-support")]
            self.observer.as_deref(),
        )?;
        let stdout = Self::take_pipe(
            &mut self.child.stdout,
            PipeStream::Stdout,
            #[cfg(test)]
            self.fixture.as_ref(),
            #[cfg(feature = "test-support")]
            self.observer.as_deref(),
        )?;
        let stderr = Self::take_pipe(
            &mut self.child.stderr,
            PipeStream::Stderr,
            #[cfg(test)]
            self.fixture.as_ref(),
            #[cfg(feature = "test-support")]
            self.observer.as_deref(),
        )?;
        Ok(RunnerPipes {
            stdin,
            stdout,
            stderr,
        })
    }

    fn take_pipe<T: AsFd>(
        pipe: &mut Option<T>,
        stream: PipeStream,
        #[cfg(test)] fixture: Option<&fixture::Context>,
        #[cfg(feature = "test-support")] observer: Option<&dyn NativeObserver>,
    ) -> Result<T, (PipeStage, io::Error)> {
        let take = PipeStage {
            stream,
            operation: PipeOperation::Take,
        };
        #[cfg(test)]
        if fixture.is_some_and(|fixture| fixture.pipe_missing(take)) {
            drop(pipe.take());
        }
        let pipe = pipe.take().ok_or_else(|| {
            (
                take,
                io::Error::new(io::ErrorKind::NotFound, "missing piped stream"),
            )
        })?;
        let get = PipeStage {
            stream,
            operation: PipeOperation::GetFlags,
        };
        let set = PipeStage {
            stream,
            operation: PipeOperation::SetFlags,
        };
        #[cfg(test)]
        if let Some(fixture) = fixture {
            fixture
                .pipe_flags(get, pipe.as_fd())
                .map_err(|error| (get, error))?;
        }
        #[cfg(feature = "test-support")]
        if let Some(observer) = observer {
            observer.pipe_flags(get).map_err(|error| (get, error))?;
        }
        let flags = retry_interrupted(|| Ok(fcntl(&pipe, FcntlArg::F_GETFL)?))
            .map_err(|error| (get, error))?;
        #[cfg(test)]
        if let Some(fixture) = fixture {
            fixture
                .pipe_flags(set, pipe.as_fd())
                .map_err(|error| (set, error))?;
        }
        #[cfg(feature = "test-support")]
        if let Some(observer) = observer {
            observer.pipe_flags(set).map_err(|error| (set, error))?;
        }
        let flags = OFlag::from_bits_retain(flags) | OFlag::O_NONBLOCK;
        retry_interrupted(|| Ok(fcntl(&pipe, FcntlArg::F_SETFL(flags))?))
            .map_err(|error| (set, error))?;
        Ok(pipe)
    }

    fn observe(&mut self, stage: WaitStage, blocking: bool) -> io::Result<Option<NativeExit>> {
        let pid = self.child.id() as libc::pid_t;
        let exit = retry_interrupted(|| {
            #[cfg(test)]
            if let Some(fixture) = &self.fixture {
                return fixture.observe(stage, pid, blocking);
            }
            let _ = stage;
            let native = || wait_event(pid, blocking)?.terminal_exit(pid);
            #[cfg(feature = "test-support")]
            if let Some(observer) = &self.observer {
                return observer.wait(stage, pid, blocking, &mut { native });
            }
            native()
        })?;
        if let Some(exit) = exit {
            let phase = if self.attempted_signal {
                ObservationPhase::AfterSignalAttempt
            } else {
                ObservationPhase::BeforeSignalAttempt
            };
            self.observation
                .get_or_insert(ExitObservation { exit, phase });
        }
        Ok(exit)
    }

    fn signal(&mut self, step: SignalStep) -> SignalOutcome {
        self.attempted_signal = true;
        let pid = self.child.id() as libc::pid_t;
        let result = match step {
            SignalStep::Direct if pid > 1 => self.send_signal(step, pid),
            SignalStep::InitialGroup | SignalStep::FinalGroup if self.original_group > 1 => {
                self.send_signal(step, -self.original_group)
            },
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid runner signal target",
            )),
        };
        match result {
            Ok(()) => SignalOutcome::Sent,
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => SignalOutcome::Missing,
            Err(error) => SignalOutcome::Failed(Arc::new(error)),
        }
    }

    fn send_signal(&self, step: SignalStep, selector: libc::pid_t) -> io::Result<()> {
        #[cfg(feature = "test-support")]
        if let Some(observer) = &self.observer {
            return observer.signal(step, selector, libc::SIGKILL, &mut || {
                native_signal(selector, libc::SIGKILL)
            });
        }
        #[cfg(test)]
        return fixture::send_signal(self.fixture.as_ref(), step, selector, libc::SIGKILL);

        #[cfg(not(test))]
        {
            let _ = (self, step);
            native_signal(selector, libc::SIGKILL)
        }
    }

    fn reap(&mut self, nonblocking: bool) -> Result<Retirement, (WaitStage, io::Error)> {
        let status = retry_interrupted(|| {
            #[cfg(test)]
            if let Some(fixture) = &self.fixture {
                return fixture.reap(&mut self.child).map(Some);
            }
            let child = &mut self.child;
            #[cfg(feature = "test-support")]
            let pid = child.id();
            let mut consume = || {
                if nonblocking {
                    child.try_wait()
                } else {
                    child.wait().map(Some)
                }
            };
            #[cfg(feature = "test-support")]
            if let Some(observer) = &self.observer {
                return observer.consume(pid, nonblocking, &mut consume);
            }
            consume()
        })
        .map_err(|error| (WaitStage::Reap, error))?;
        Ok(match status {
            Some(status) => self.finish(RetirementOutcome::Reaped(status)),
            None => self.report(RetirementOutcome::Pending(PendingReason::ExitUnconfirmed)),
        })
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn child(&mut self) -> &mut Child {
        &mut self.child
    }

    pub(crate) fn reaped_status(&self) -> Option<ExitStatus> {
        match self.progress {
            Progress::Finished(RetirementOutcome::Reaped(status)) => Some(status),
            _ => None,
        }
    }

    fn wait_failed(&mut self, stage: WaitStage, error: io::Error) -> Retirement {
        let lost = error.raw_os_error() == Some(libc::ECHILD);
        let error = Arc::new(error);
        if stage == WaitStage::Confirmation {
            self.confirmation = Confirmation::Failed(Arc::clone(&error));
        }
        let failure = WaitFailure { stage, error };
        if lost {
            return self.finish(RetirementOutcome::Lost(failure));
        }
        self.report(RetirementOutcome::Pending(PendingReason::Wait(failure)))
    }

    fn finish(&mut self, outcome: RetirementOutcome) -> Retirement {
        let report = self.report(outcome.clone());
        self.progress = Progress::Finished(outcome);
        report
    }

    fn report(&self, outcome: RetirementOutcome) -> Retirement {
        Retirement {
            observation: self.observation,
            initial_group: self.initial_group.clone(),
            direct: self.direct.clone(),
            confirmation: self.confirmation.clone(),
            final_group: self.final_group.clone(),
            outcome,
        }
    }

    fn close_attached_pipes(&mut self) {
        drop(self.child.stdin.take());
        drop(self.child.stdout.take());
        drop(self.child.stderr.take());
    }
}

impl Drop for ProcessSupervisor {
    fn drop(&mut self) {
        self.close_attached_pipes();
        let _ = self.retire();
        #[cfg(feature = "test-support")]
        if let Some(observer) = &self.observer {
            observer.destroyed();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SignalStep {
    InitialGroup,
    Direct,
    FinalGroup,
}

#[cfg_attr(feature = "test-support", inline(never))]
fn native_signal(selector: libc::pid_t, signal: libc::c_int) -> io::Result<()> {
    // The caller holds wait authority for the positive Child PID and has
    // validated the selector. In unit tests the fixture also guards this call.
    let signal = (signal != 0)
        .then(|| Signal::try_from(signal))
        .transpose()?;
    Ok(kill(nix::unistd::Pid::from_raw(selector), signal)?)
}

/// Verify executable-local signal interception through the retirement call path.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn probe_signal_binding() -> io::Result<()> {
    // Signal zero only queries the calling process if there is no interposer.
    native_signal(nix::unistd::getpid().as_raw(), 0)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct WaitEvent {
    pid: libc::pid_t,
    code: libc::c_int,
    status: libc::c_int,
}

impl WaitEvent {
    const NONE: Self = Self {
        pid: 0,
        code: 0,
        status: 0,
    };

    fn terminal_exit(self, pid: libc::pid_t) -> io::Result<Option<NativeExit>> {
        let exit = match self.code {
            libc::CLD_EXITED => NativeExit::Exited(self.status),
            libc::CLD_KILLED | libc::CLD_DUMPED => NativeExit::Signaled(self.status),
            _ => return Ok(None),
        };
        if self.pid != pid {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "waitid returned a different runner PID",
            ));
        }
        Ok(Some(exit))
    }
}

// Keep the native record available to the unit-test guard, which independently
// verifies the identity and expected outcome without consuming this event.
fn wait_event(pid: libc::pid_t, blocking: bool) -> io::Result<WaitEvent> {
    // nix has no waitid on macOS. On Linux it calls libc, where the native test
    // observes the call. It cannot name a realtime signal and fails with EINVAL
    // for a child killed by one. WNOWAIT left that exit for rustix to read.
    #[cfg(target_os = "linux")]
    {
        use nix::sys::wait::{waitid, Id, WaitPidFlag, WaitStatus};
        let mut flags = WaitPidFlag::WEXITED | WaitPidFlag::WNOWAIT;
        if !blocking {
            flags |= WaitPidFlag::WNOHANG;
        }
        match waitid(Id::Pid(nix::unistd::Pid::from_raw(pid)), flags) {
            Ok(WaitStatus::Exited(pid, status)) => {
                return Ok(WaitEvent {
                    pid: pid.as_raw(),
                    code: libc::CLD_EXITED,
                    status,
                })
            },
            Ok(WaitStatus::Signaled(pid, signal, dumped)) => {
                return Ok(WaitEvent {
                    pid: pid.as_raw(),
                    code: if dumped {
                        libc::CLD_DUMPED
                    } else {
                        libc::CLD_KILLED
                    },
                    status: signal as libc::c_int,
                })
            },
            Ok(_) => return Ok(WaitEvent::NONE),
            Err(nix::errno::Errno::EINVAL) => {},
            Err(error) => return Err(error.into()),
        }
    }
    raw_wait_event(pid, blocking)
}

fn raw_wait_event(pid: libc::pid_t, blocking: bool) -> io::Result<WaitEvent> {
    use rustix::process::{waitid, Pid, WaitId, WaitIdOptions};
    let child = Pid::from_raw(pid).ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?;
    let mut options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
    if !blocking {
        options |= WaitIdOptions::NOHANG;
    }
    Ok(match waitid(WaitId::Pid(child), options)? {
        None => WaitEvent::NONE,
        Some(event) => WaitEvent {
            // This waits for no other process.
            pid,
            code: event.raw_code(),
            status: event
                .exit_status()
                .or_else(|| event.terminating_signal())
                .unwrap_or_default(),
        },
    })
}

fn retry_interrupted<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match operation() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

#[cfg(test)]
#[path = "unit/supervisor_fixture.rs"]
pub(crate) mod fixture;

#[cfg(test)]
#[path = "unit/supervisor.rs"]
mod tests;

/// Per-owner fixture hooks. Acquisition precedes publication. After setup
/// the owner serializes callbacks, so they must never block on fixture gates.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub trait NativeObserver: fmt::Debug + Send + Sync {
    fn acquired(&self, _pid: u32) {}
    fn pipe_flags(&self, _stage: PipeStage) -> io::Result<()> {
        Ok(())
    }
    fn suppress_pair(&self, _child: &mut Child) -> bool {
        false
    }
    fn wait(
        &self,
        _stage: WaitStage,
        _pid: i32,
        _blocking: bool,
        native: &mut dyn FnMut() -> io::Result<Option<NativeExit>>,
    ) -> io::Result<Option<NativeExit>> {
        native()
    }
    fn signal(
        &self,
        step: SignalStep,
        selector: i32,
        signal: i32,
        native: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<()>;
    fn consume(
        &self,
        pid: u32,
        nonblocking: bool,
        native: &mut dyn FnMut() -> io::Result<Option<ExitStatus>>,
    ) -> io::Result<Option<ExitStatus>>;
    fn cached(&self, retire: &mut dyn FnMut() -> Retirement) -> Retirement {
        retire()
    }
    fn entry(&self, _status: bool) {}
    fn outcome(&self, _report: &Retirement) {}
    fn destroyed(&self) {}
    fn reap_pending(&self) {}
}
