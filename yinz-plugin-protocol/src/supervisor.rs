//! Exclusive ownership of a runner child and its original process group.
//!
//! Enable `process-supervisor` on Linux or macOS. The caller must give the
//! supervisor sole wait authority. Broad waiters, automatic SIGCHLD reaping,
//! and command hooks that defeat process group setup invalidate that contract.
//! The group signals reach signalable members still in the original group at
//! the time of each attempt. Retirement can block after an accepted direct
//! SIGKILL while the kernel delivers termination. Drop is best effort.

use std::fmt;
use std::io;
use std::os::fd::AsRawFd;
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
    ReapPending,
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
        let child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(SetupError::Spawn)?;
        let mut supervisor = Self {
            // On Unix Child::id comes from the positive pid_t returned by spawn.
            original_group: child.id() as libc::pid_t,
            child,
            progress: Progress::Owned,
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
        match &self.progress {
            Progress::Finished(outcome) => return self.report(outcome.clone()),
            Progress::ReapPending => return self.reap(),
            Progress::Owned => {},
        }

        match self.observe(WaitStage::RetirementEntry, false) {
            Err(error) => return self.wait_failed(WaitStage::RetirementEntry, error),
            Ok(Some(_)) => {},
            Ok(None) => {
                self.initial_group = self.signal(SignalStep::InitialGroup);
                self.direct = self.signal(SignalStep::Direct);
                let blocking = matches!(self.direct, SignalOutcome::Sent);
                match self.observe(WaitStage::Confirmation, blocking) {
                    Ok(Some(_)) => {},
                    Ok(None) => {
                        self.confirmation = Confirmation::Unconfirmed;
                        return self
                            .report(RetirementOutcome::Pending(PendingReason::ExitUnconfirmed));
                    },
                    Err(error) => return self.wait_failed(WaitStage::Confirmation, error),
                }
            },
        }
        self.confirmation = Confirmation::Exited;
        self.final_group = self.signal(SignalStep::FinalGroup);
        self.progress = Progress::ReapPending;
        self.reap()
    }

    fn take_pipes(&mut self) -> Result<RunnerPipes, (PipeStage, io::Error)> {
        let stdin = Self::take_pipe(
            &mut self.child.stdin,
            PipeStream::Stdin,
            #[cfg(test)]
            self.fixture.as_ref(),
        )?;
        let stdout = Self::take_pipe(
            &mut self.child.stdout,
            PipeStream::Stdout,
            #[cfg(test)]
            self.fixture.as_ref(),
        )?;
        let stderr = Self::take_pipe(
            &mut self.child.stderr,
            PipeStream::Stderr,
            #[cfg(test)]
            self.fixture.as_ref(),
        )?;
        Ok(RunnerPipes {
            stdin,
            stdout,
            stderr,
        })
    }

    fn take_pipe<T: AsRawFd>(
        pipe: &mut Option<T>,
        stream: PipeStream,
        #[cfg(test)] fixture: Option<&fixture::Context>,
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
        let fd = pipe.as_raw_fd();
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
            fixture.pipe_flags(get, fd).map_err(|error| (get, error))?;
        }
        // The owned pipe keeps fd valid for both descriptor operations.
        let flags = retry_interrupted(|| syscall(unsafe { libc::fcntl(fd, libc::F_GETFL) }))
            .map_err(|error| (get, error))?;
        #[cfg(test)]
        if let Some(fixture) = fixture {
            fixture.pipe_flags(set, fd).map_err(|error| (set, error))?;
        }
        retry_interrupted(|| {
            syscall(unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) })
        })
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
            wait_event(pid, blocking)?.terminal_exit(pid)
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
        #[cfg(test)]
        return fixture::send_signal(self.fixture.as_ref(), step, selector, libc::SIGKILL);

        #[cfg(not(test))]
        {
            let _ = (self, step);
            native_signal(selector, libc::SIGKILL)
        }
    }

    fn reap(&mut self) -> Retirement {
        match retry_interrupted(|| {
            #[cfg(test)]
            if let Some(fixture) = &self.fixture {
                return fixture.reap(&mut self.child);
            }
            self.child.wait()
        }) {
            Ok(status) => self.finish(RetirementOutcome::Reaped(status)),
            Err(error) => self.wait_failed(WaitStage::Reap, error),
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
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SignalStep {
    InitialGroup,
    Direct,
    FinalGroup,
}

#[cfg_attr(feature = "test-support", inline(never))]
fn native_signal(selector: libc::pid_t, signal: libc::c_int) -> io::Result<()> {
    // The caller holds wait authority for the positive Child PID and has
    // validated the selector. In unit tests the fixture also guards this call.
    syscall(unsafe { libc::kill(selector, signal) }).map(|_| ())
}

/// Verify executable-local signal interception through the retirement call path.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn probe_signal_binding() -> io::Result<()> {
    // Signal zero only queries the calling process if there is no interposer.
    native_signal(unsafe { libc::getpid() }, 0)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct WaitEvent {
    pid: libc::pid_t,
    code: libc::c_int,
    status: libc::c_int,
}

impl WaitEvent {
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
    // Some kernels leave the record untouched on the WNOHANG no-event path.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let mut flags = libc::WEXITED | libc::WNOWAIT;
    if !blocking {
        flags |= libc::WNOHANG;
    }
    // info is writable and waitid observes only the specified direct child.
    syscall(unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags) })?;
    if info.si_signo == 0 {
        return Ok(WaitEvent {
            pid: 0,
            code: 0,
            status: 0,
        });
    }
    // A populated SIGCHLD record has the child PID and status fields.
    Ok(WaitEvent {
        pid: unsafe { info.si_pid() },
        code: info.si_code,
        status: unsafe { info.si_status() },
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

fn syscall(result: libc::c_int) -> io::Result<libc::c_int> {
    if result == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(result)
}

#[cfg(test)]
#[path = "unit/supervisor_fixture.rs"]
pub(crate) mod fixture;

#[cfg(test)]
#[path = "unit/supervisor.rs"]
mod tests;
