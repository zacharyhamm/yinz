#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::io;
use std::process::{ChildStderr, ChildStdin, ChildStdout, Command};
use yinz_plugin_protocol::supervisor::{
    CleanupOwner, Confirmation, ExitObservation, NativeExit, ObservationPhase, PendingReason,
    PipeOperation, PipeSetupError, PipeStage, PipeStream, ProcessStatus, ProcessSupervisor,
    Retirement, RetirementOutcome, RunnerPipes, SetupError, SignalOutcome, SpawnedRunner,
    WaitFailure, WaitStage,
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
