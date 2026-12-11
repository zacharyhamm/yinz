#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::io;
use std::process::{ChildStderr, ChildStdin, ChildStdout, Command};
use yinz_plugin_protocol::supervisor::{
    CleanupOwner, Confirmation, ExitObservation, NativeExit, ObservationPhase, PendingReason,
    PipeOperation, PipeSetupError, PipeStage, PipeStream, ProcessStatus, ProcessSupervisor,
    Retirement, RetirementOutcome, RunnerPipes, SetupError, SignalOutcome, SpawnedRunner,
    WaitFailure, WaitStage,
};
use yinz_plugin_protocol::{
    exchange::{FrameExchange, Interrupt},
    frame::FrameCodec,
};

#[test]
fn public_supervisor_api_is_accessible() {
    let _: fn(Command) -> Result<SpawnedRunner, SetupError> = ProcessSupervisor::spawn;
    let _: fn(&mut ProcessSupervisor) -> io::Result<ProcessStatus> = ProcessSupervisor::status;
    let _: fn(&mut ProcessSupervisor) -> Retirement = ProcessSupervisor::retire;
    let _: fn(&mut CleanupOwner) -> Retirement = CleanupOwner::retry;

    let _ = |runner: SpawnedRunner| {
        let SpawnedRunner {
            supervisor,
            pipes:
                RunnerPipes {
                    stdin,
                    stdout,
                    stderr,
                },
        } = runner;
        let _: (ProcessSupervisor, ChildStdin, ChildStdout, ChildStderr) =
            (supervisor, stdin, stdout, stderr);
    };
    let _ = |error: SetupError| match error {
        SetupError::Spawn(source) => {
            let _: io::Error = source;
        },
        SetupError::Pipe(error) => {
            let PipeSetupError {
                stage: PipeStage { stream, operation },
                source,
                cleanup,
                pending,
            } = *error;
            let _: (
                PipeStream,
                PipeOperation,
                io::Error,
                Retirement,
                Option<CleanupOwner>,
            ) = (stream, operation, source, cleanup, pending);
        },
    };
    let _ = |status: ProcessStatus| match status {
        ProcessStatus::Running => {},
        ProcessStatus::Exited(ExitObservation { exit, phase }) => {
            let _: (NativeExit, ObservationPhase) = (exit, phase);
        },
        ProcessStatus::Retired(retired) => {
            let _: Retirement = retired;
        },
    };
    let _ = |report: Retirement| {
        let Retirement {
            observation,
            initial_group,
            direct,
            confirmation,
            final_group,
            outcome,
        } = report;
        let _: (
            Option<ExitObservation>,
            SignalOutcome,
            SignalOutcome,
            Confirmation,
            SignalOutcome,
        ) = (
            observation,
            initial_group,
            direct,
            confirmation,
            final_group,
        );
        match outcome {
            RetirementOutcome::Pending(PendingReason::ExitUnconfirmed) => {},
            RetirementOutcome::Pending(PendingReason::Wait(failure))
            | RetirementOutcome::Lost(failure) => {
                let WaitFailure { stage, error } = failure;
                let _: (WaitStage, &io::Error) = (stage, &error);
            },
            RetirementOutcome::Reaped(status) => {
                let _: std::process::ExitStatus = status;
            },
        }
    };
}

#[test]
fn public_exchange_round_trips() {
    round_trip(FrameExchange::spawn);
}

#[test]
fn public_steel_compatible_exchange_round_trips() {
    round_trip(FrameExchange::spawn_steel_compatible);
}

fn round_trip(spawn: fn(Command, FrameCodec) -> Result<FrameExchange, SetupError>) {
    use std::os::unix::process::CommandExt;
    use std::time::{Duration, Instant};
    let mut command = Command::new("/bin/cat");
    // Only async-signal-safe operations between fork and exec.
    unsafe {
        command.pre_exec(|| {
            let mut set = std::mem::zeroed();
            if libc::signal(libc::SIGALRM, libc::SIG_DFL) == libc::SIG_ERR
                || libc::sigemptyset(&mut set) != 0
                || libc::sigaddset(&mut set, libc::SIGALRM) != 0
                || libc::sigprocmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut()) != 0
            {
                return Err(io::Error::last_os_error());
            }
            libc::alarm(45);
            Ok(())
        });
    }
    let mut peer = spawn(command, FrameCodec::new(16)).unwrap();
    let token = Interrupt::default();
    let deadline = Instant::now() + Duration::from_secs(10);
    peer.send(b"\xff\0", deadline, &token).unwrap();
    assert_eq!(peer.receive(deadline, &token).unwrap(), b"\xff\0");
    assert!(peer.terminal().is_none());
    assert!(!peer.stdout_eof() && !peer.broken_input());
}
