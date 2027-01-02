use super::fixture::*;
use super::*;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn warm_script(directory: &Path, body: &str) -> PathBuf {
    let path = directory.join("runner fixture.sh");
    yinz_test_support::write_warm_script(&path, body);
    path
}

fn warm_gate(directory: &Path) -> PathBuf {
    warm_script(directory, &format!("{READY}\n{GATE_LOOP}"))
}

fn observed(exit: NativeExit, phase: ObservationPhase) -> Option<ExitObservation> {
    Some(ExitObservation { exit, phase })
}

fn reaped(report: &Retirement) -> ExitStatus {
    let RetirementOutcome::Reaped(status) = report.outcome else {
        panic!("expected a reaped child, got {report:?}");
    };
    status
}

fn retired(status: ProcessStatus) -> Retirement {
    let ProcessStatus::Retired(report) = status else {
        panic!("expected a completed retirement, got {status:?}");
    };
    report
}

fn assert_stored_stages(stored: &Retirement, original: &Retirement) {
    for (stored, original) in [
        (&stored.initial_group, &original.initial_group),
        (&stored.direct, &original.direct),
        (&stored.final_group, &original.final_group),
    ] {
        match (stored, original) {
            (SignalOutcome::Failed(stored), SignalOutcome::Failed(original)) => {
                assert!(Arc::ptr_eq(stored, original));
            },
            _ => assert_eq!(
                std::mem::discriminant(stored),
                std::mem::discriminant(original)
            ),
        }
    }
    match (&stored.confirmation, &original.confirmation) {
        (Confirmation::Failed(stored), Confirmation::Failed(original)) => {
            assert!(Arc::ptr_eq(stored, original));
        },
        (stored, original) => assert_eq!(
            std::mem::discriminant(stored),
            std::mem::discriminant(original)
        ),
    }
}

fn spawn_on_gate(
    mut command: Command,
    deadline: Instant,
    config: Config,
) -> (Fixture, SpawnedRunner) {
    let fixture = Fixture::arm(&mut command, deadline, config);
    let registration = register(&fixture.context);
    let runner = ProcessSupervisor::spawn(command).unwrap();
    drop(registration);
    (fixture, runner)
}

mod public_api {
    use super::*;
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn public_supervisor_owns_process_and_pipes() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().canonicalize().unwrap();
        let path = warm_script(
            temp.path(),
            &format!(
                r#"
{READY}
if IFS= read -r request; then
    printf '%s\n' "$0" "$1"
    pwd -P
    printf '%s\n' "$PATH" "$YINZ_TEST_RUNNER_OVERRIDE" "${{HOME-removed}}" "$request"
    printf 'worker stderr\n' >&2
fi
{GATE_LOOP}
"#
            ),
        );
        let mut command = Command::new(&path);
        command
            .arg("argument with spaces")
            .current_dir(&cwd)
            .env("YINZ_TEST_RUNNER_OVERRIDE", "previous")
            .env("YINZ_TEST_RUNNER_OVERRIDE", "override")
            .env_remove("HOME")
            .process_group(1)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let inherited_path = std::env::var_os("PATH").expect("test harness has a PATH");
        let deadline = deadline();
        let (
            fixture,
            SpawnedRunner {
                mut supervisor,
                mut pipes,
            },
        ) = spawn_on_gate(
            command,
            deadline,
            Config {
                set_append: true,
                ..Config::terminal(NativeExit::Exited(EXIT))
            },
        );
        assert!(matches!(
            supervisor.status().unwrap(),
            ProcessStatus::Running
        ));
        for fd in [
            pipes.stdin.as_fd(),
            pipes.stdout.as_fd(),
            pipes.stderr.as_fd(),
        ] {
            assert_ne!(descriptor_flags(fd).unwrap() & libc::O_NONBLOCK, 0);
        }
        assert_ne!(descriptor_flags(&pipes.stdout).unwrap() & libc::O_APPEND, 0);
        pipes.stdin.write_all(b"message through stdin\n").unwrap();
        let expected = [
            path.as_os_str().as_bytes(),
            b"\nargument with spaces\n",
            cwd.as_os_str().as_bytes(),
            b"\n",
            inherited_path.as_bytes(),
            b"\noverride\nremoved\nmessage through stdin\n",
        ]
        .concat();
        let mut stdout = vec![0; expected.len()];
        read_exact_until(&mut pipes.stdout, &mut stdout, deadline).unwrap();
        assert_eq!(stdout, expected);
        let mut stderr = [0; 14];
        read_exact_until(&mut pipes.stderr, &mut stderr, deadline).unwrap();
        assert_eq!(&stderr, b"worker stderr\n");

        let pid = fixture.pid();
        fixture.request_exit();
        assert_eq!(
            await_terminal(pid, deadline).unwrap(),
            NativeExit::Exited(EXIT)
        );
        let ProcessStatus::Exited(observation) = supervisor.status().unwrap() else {
            panic!("public status should see the held terminal event");
        };
        let report = supervisor.retire();
        assert_eq!(
            Some(observation),
            observed(
                NativeExit::Exited(EXIT),
                ObservationPhase::BeforeSignalAttempt
            )
        );
        assert_eq!(report.observation, Some(observation));
        assert_eq!(reaped(&report).code(), Some(EXIT));
        assert_reaped(pid);
        fixture.check_guard(|guard| {
            assert_eq!(guard.refusal, None);
            let [attempt] = guard.forwarded.as_slice() else {
                panic!("{guard:?}")
            };
            assert_eq!(attempt.step, SignalStep::FinalGroup);
            assert_eq!(attempt.selector, -pid);
            assert_eq!(
                attempt.witness.terminal_exit(pid).unwrap(),
                Some(NativeExit::Exited(EXIT))
            );
        });
        for fd in [
            pipes.stdin.as_fd(),
            pipes.stdout.as_fd(),
            pipes.stderr.as_fd(),
        ] {
            assert_ne!(descriptor_flags(fd).unwrap() & libc::O_NONBLOCK, 0);
        }
    }
}

mod process {
    use super::*;

    #[test]
    fn independent_gate_preserves_missing_executable_error() {
        let temp = tempfile::tempdir().unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(3);
        let error = Independent::spawn(&temp.path().join("missing"), None, deadline)
            .err()
            .expect("the missing executable must fail during spawn");
        assert_eq!(error.raw_os_error(), Some(libc::ENOENT));
    }

    // nix observes the exit first and cannot name this signal.
    #[cfg(target_os = "linux")]
    #[test]
    fn death_by_realtime_signal_is_observed_and_stays_waitable() {
        let signal = libc::SIGRTMIN();
        let mut child = Command::new("/bin/sh")
            .args(["-c", &format!("kill -{signal} $$")])
            .spawn()
            .unwrap();
        let pid = child.id() as libc::pid_t;
        for blocking in [true, false] {
            let event = wait_event(pid, blocking).unwrap();
            assert_eq!(
                event.terminal_exit(pid).unwrap(),
                Some(NativeExit::Signaled(signal))
            );
        }
        assert_eq!(child.wait().unwrap().signal(), Some(signal));
    }

    #[test]
    fn terminal_child_reserves_original_group_through_final_signal() {
        let temp = tempfile::tempdir().unwrap();
        let path = warm_gate(temp.path());
        let deadline = deadline();
        let mut sentinel = Independent::spawn(&path, None, deadline).unwrap();
        let (
            fixture,
            SpawnedRunner {
                mut supervisor,
                pipes: _pipes,
            },
        ) = spawn_on_gate(
            Command::new(&path),
            deadline,
            Config {
                disjoint_group: Some(sentinel.pid()),
                ..Config::terminal(NativeExit::Exited(EXIT))
            },
        );
        let pid = fixture.pid();
        let mut member = Independent::spawn(&path, Some(pid), deadline).unwrap();
        fixture.require_live_member(member.pid());
        fixture.request_exit();
        assert_eq!(
            await_terminal(pid, deadline).unwrap(),
            NativeExit::Exited(EXIT)
        );

        let report = supervisor.retire();
        assert_eq!(reaped(&report).code(), Some(EXIT));
        assert_eq!(
            report.observation,
            observed(
                NativeExit::Exited(EXIT),
                ObservationPhase::BeforeSignalAttempt
            )
        );
        assert!(matches!(report.initial_group, SignalOutcome::Skipped));
        assert!(matches!(report.direct, SignalOutcome::Skipped));
        assert!(matches!(report.confirmation, Confirmation::Exited));
        assert!(matches!(report.final_group, SignalOutcome::Sent));
        assert_eq!(member.reap().signal(), Some(libc::SIGKILL));
        assert_reaped(pid);
        sentinel.ping();
        fixture.check_guard(|guard| {
            assert_eq!(guard.refusal, None);
            let [attempt] = guard.forwarded.as_slice() else {
                panic!("{guard:?}")
            };
            assert_eq!(
                (attempt.step, attempt.selector, attempt.error),
                (SignalStep::FinalGroup, -pid, None)
            );
            assert_eq!(
                attempt.witness.terminal_exit(pid).unwrap(),
                Some(NativeExit::Exited(EXIT))
            );
        });
        assert_eq!(
            fixture.context.take_trace(),
            [
                Operation::Observe(WaitStage::RetirementEntry, pid, false),
                Operation::Signal(SignalStep::FinalGroup, -pid, libc::SIGKILL),
                Operation::Reap(pid),
            ]
        );
        for stored in [retired(supervisor.status().unwrap()), supervisor.retire()] {
            assert_eq!(reaped(&stored), reaped(&report));
            assert_eq!(stored.observation, report.observation);
            assert_stored_stages(&stored, &report);
        }
        drop(supervisor);
        assert!(fixture.context.take_trace().is_empty());
        sentinel.request_exit();
        assert_eq!(sentinel.reap().code(), Some(EXIT));
    }

    #[test]
    fn cached_wait_status_cannot_satisfy_final_guard_after_early_reap() {
        let temp = tempfile::tempdir().unwrap();
        let path = warm_gate(temp.path());
        let mut fixture = Independent::spawn(&path, None, deadline()).unwrap();
        let pid = fixture.pid();
        let mut guard = ForwardGuard::default();
        guard.enroll(pid, pid, [SignalStep::FinalGroup], NativeExit::Exited(EXIT));
        fixture.request_exit();
        assert_eq!(fixture.reap().code(), Some(EXIT));
        assert_reaped(pid);
        let result = guard.dispatch(
            SignalStep::FinalGroup,
            -pid,
            libc::SIGKILL,
            |pid| wait_event(pid, false),
            |_, _| panic!("a consumed wait must refuse forwarding"),
        );
        assert!(result.is_err());
        assert_eq!(guard.refusal, Some(GuardRefusal::Reservation));
        assert!(guard.forwarded.is_empty());
    }
}

mod setup {
    use super::*;

    fn pipe_error(result: Result<SpawnedRunner, SetupError>) -> Box<PipeSetupError> {
        let Err(SetupError::Pipe(error)) = result else {
            panic!("expected a typed pipe setup error, got {result:?}");
        };
        error
    }

    fn verify_initial_retirement(fixture: &Fixture) {
        let pid = fixture.pid();
        fixture.assert_pipes_closed_while_live();
        assert_eq!(
            fixture.context.take_trace(),
            [
                Operation::Observe(WaitStage::RetirementEntry, pid, false),
                Operation::Signal(SignalStep::InitialGroup, -pid, libc::SIGKILL),
                Operation::Signal(SignalStep::Direct, pid, libc::SIGKILL),
                Operation::Observe(WaitStage::Confirmation, pid, true),
                Operation::Signal(SignalStep::FinalGroup, -pid, libc::SIGKILL),
                Operation::Reap(pid),
            ]
        );
        fixture.check_guard(|guard| {
            assert_eq!(guard.refusal, None);
            let [initial, direct, final_group] = guard.forwarded.as_slice() else {
                panic!("{guard:?}")
            };
            assert_eq!(
                (initial.step, initial.selector),
                (SignalStep::InitialGroup, -pid)
            );
            assert_eq!((direct.step, direct.selector), (SignalStep::Direct, pid));
            assert_eq!(
                (final_group.step, final_group.selector),
                (SignalStep::FinalGroup, -pid)
            );
            assert_eq!(
                final_group.witness.terminal_exit(pid).unwrap(),
                Some(NativeExit::Signaled(libc::SIGKILL))
            );
        });
    }

    #[test]
    fn spawn_error_has_no_owned_cleanup() {
        let directory = tempfile::tempdir().unwrap();
        let error =
            ProcessSupervisor::spawn(Command::new(directory.path().join("missing"))).unwrap_err();
        assert!(
            matches!(error, SetupError::Spawn(source) if source.kind() == io::ErrorKind::NotFound)
        );
    }

    fn inject_pipe_failures(operation: PipeOperation, errno: i32) {
        let temp = tempfile::tempdir().unwrap();
        let path = warm_gate(temp.path());
        let deadline = deadline();
        for stream in [PipeStream::Stdin, PipeStream::Stdout, PipeStream::Stderr] {
            let stage = PipeStage { stream, operation };
            let mut command = Command::new(&path);
            let fixture = Fixture::arm(
                &mut command,
                deadline,
                Config {
                    pipe_fault: Some((stage, errno)),
                    ..Config::cleanup_live()
                },
            );
            let _registration = register(&fixture.context);
            let error = pipe_error(ProcessSupervisor::spawn(command));
            assert_eq!(error.stage, stage);
            if operation == PipeOperation::Take {
                assert_eq!(error.source.kind(), io::ErrorKind::NotFound);
                assert_eq!(error.source.to_string(), "missing piped stream");
            } else {
                assert_eq!(error.source.raw_os_error(), Some(errno));
            }
            assert!(error.pending.is_none());
            assert_eq!(reaped(&error.cleanup).signal(), Some(libc::SIGKILL));
            verify_initial_retirement(&fixture);
            assert_reaped(fixture.pid());
        }
    }

    #[test]
    fn missing_pipe_retires_with_all_parent_ends_closed() {
        inject_pipe_failures(PipeOperation::Take, libc::ENOENT);
    }

    #[test]
    fn get_flags_failure_retires_with_all_parent_ends_closed() {
        inject_pipe_failures(PipeOperation::GetFlags, libc::EBADF);
    }

    #[test]
    fn set_flags_failure_retires_with_all_parent_ends_closed() {
        inject_pipe_failures(PipeOperation::SetFlags, libc::EINVAL);
    }

    #[test]
    fn pending_setup_owner_retries_at_reap() {
        let temp = tempfile::tempdir().unwrap();
        let path = warm_gate(temp.path());
        let deadline = deadline();
        let stage = PipeStage {
            stream: PipeStream::Stdout,
            operation: PipeOperation::SetFlags,
        };
        let mut command = Command::new(&path);
        let fixture = Fixture::arm(
            &mut command,
            deadline,
            Config {
                pipe_fault: Some((stage, libc::EINVAL)),
                fail_reap_once: true,
                ..Config::cleanup_live()
            },
        );
        let registration = register(&fixture.context);
        let mut error = pipe_error(ProcessSupervisor::spawn(command));
        drop(registration);
        assert_eq!(error.stage, stage);
        assert_eq!(error.source.raw_os_error(), Some(libc::EINVAL));
        assert!(matches!(
            &error.cleanup.outcome,
            RetirementOutcome::Pending(PendingReason::Wait(WaitFailure { stage: WaitStage::Reap, error }))
            if error.raw_os_error() == Some(libc::EIO)
        ));
        assert_eq!(
            error.cleanup.observation,
            observed(
                NativeExit::Signaled(libc::SIGKILL),
                ObservationPhase::AfterSignalAttempt
            )
        );
        verify_initial_retirement(&fixture);

        let pid = fixture.pid();
        let mut pending = error
            .pending
            .take()
            .expect("setup cleanup must retain its owner");
        assert_eq!(pending.0.child.id() as libc::pid_t, pid);
        assert_eq!(pending.0.original_group, pid);
        assert_eq!(
            await_terminal(pid, deadline).unwrap(),
            NativeExit::Signaled(libc::SIGKILL)
        );
        let report = pending.retry();
        assert_eq!(fixture.context.take_trace(), [Operation::Reap(pid)]);
        assert_eq!(reaped(&report).signal(), Some(libc::SIGKILL));
        assert_eq!(report.observation, error.cleanup.observation);
        fixture.check_guard(|guard| {
            let forwarded = guard.forwarded.last().unwrap().error;
            // Darwin can return EPERM when the group holds only the terminal child.
            for final_group in [&error.cleanup.final_group, &report.final_group] {
                assert!(
                    signal_matches(forwarded, final_group),
                    "final group outcome {final_group:?} did not match native errno {forwarded:?}"
                );
            }
        });
        assert_reaped(pid);
    }

    #[test]
    fn unenrolled_setup_unwind_refuses_native_signals() {
        let temp = tempfile::tempdir().unwrap();
        let path = warm_gate(temp.path());
        let mut command = Command::new(&path);
        let fixture = Fixture::arm(
            &mut command,
            deadline(),
            Config {
                unwind_before_enrollment: true,
                ..Config::cleanup_live()
            },
        );
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _registration = register(&fixture.context);
            ProcessSupervisor::spawn(command)
        }))
        .unwrap_err();
        assert_eq!(
            caught.downcast_ref::<&str>(),
            Some(&"injected unwind before enrollment")
        );
        assert!(registered().is_none());
        let pid = fixture.pid();
        assert_eq!(
            fixture.context.take_trace(),
            [
                Operation::Observe(WaitStage::RetirementEntry, pid, false),
                Operation::Signal(SignalStep::InitialGroup, -pid, libc::SIGKILL),
                Operation::Signal(SignalStep::Direct, pid, libc::SIGKILL),
                Operation::Observe(WaitStage::Confirmation, pid, false),
            ]
        );
        fixture.check_guard(|guard| {
            assert_eq!(guard.refusal, Some(GuardRefusal::Unenrolled));
            assert!(guard.forwarded.is_empty());
        });
        fixture.assert_unenrolled_live();
        assert_eq!(
            fixture.fallback_reap().unwrap().unwrap().code(),
            Some(FALLBACK_EXIT)
        );
    }

    #[test]
    fn forwarding_guard_refuses_mismatches_before_any_signal() {
        const PID: libc::pid_t = 271;
        const PGID: libc::pid_t = 280;
        use GuardRefusal::*;
        use SignalStep::*;
        let terminal = WaitEvent {
            pid: PID,
            code: libc::CLD_EXITED,
            status: EXIT,
        };
        let no_event = WaitEvent {
            pid: 0,
            code: 0,
            status: 0,
        };
        assert!(send_signal(None, FinalGroup, -PGID, libc::SIGKILL).is_err());
        let mut unenrolled = ForwardGuard::default();
        assert!(unenrolled
            .dispatch(
                FinalGroup,
                -PGID,
                libc::SIGKILL,
                |_| Ok(terminal),
                |_, _| panic!("unenrolled fixture forwarded")
            )
            .is_err());
        assert_eq!(unenrolled.refusal, Some(Unenrolled));
        assert!(unenrolled.forwarded.is_empty());

        for (expected_step, step, selector, signal, witness, reason) in [
            (FinalGroup, Direct, PID, libc::SIGKILL, Ok(terminal), Step),
            (
                InitialGroup,
                InitialGroup,
                -PID,
                libc::SIGKILL,
                Ok(no_event),
                Selector,
            ),
            (Direct, Direct, PGID, libc::SIGKILL, Ok(no_event), Selector),
            (
                FinalGroup,
                FinalGroup,
                -PID,
                libc::SIGKILL,
                Ok(terminal),
                Selector,
            ),
            (
                FinalGroup,
                FinalGroup,
                0,
                libc::SIGKILL,
                Ok(terminal),
                Selector,
            ),
            (
                FinalGroup,
                FinalGroup,
                -1,
                libc::SIGKILL,
                Ok(terminal),
                Selector,
            ),
            (
                FinalGroup,
                FinalGroup,
                -PGID,
                libc::SIGSTOP,
                Ok(terminal),
                Signal,
            ),
            (
                FinalGroup,
                FinalGroup,
                -PGID,
                libc::SIGKILL,
                Ok(no_event),
                Reservation,
            ),
            (
                Direct,
                Direct,
                PID,
                libc::SIGKILL,
                Err(libc::ECHILD),
                Reservation,
            ),
            (
                FinalGroup,
                FinalGroup,
                -PGID,
                libc::SIGKILL,
                Ok(WaitEvent {
                    pid: PGID,
                    ..terminal
                }),
                Reservation,
            ),
            (
                FinalGroup,
                FinalGroup,
                -PGID,
                libc::SIGKILL,
                Ok(WaitEvent {
                    status: EXIT + 1,
                    ..terminal
                }),
                Reservation,
            ),
        ] {
            let mut guard = ForwardGuard::default();
            guard.enroll(PID, PGID, [expected_step], NativeExit::Exited(EXIT));
            assert!(guard
                .dispatch(
                    step,
                    selector,
                    signal,
                    |pid| {
                        assert_eq!(pid, PID);
                        witness.map_err(io::Error::from_raw_os_error)
                    },
                    |_, _| panic!("wrong cleanup call forwarded")
                )
                .is_err());
            assert_eq!(guard.refusal, Some(reason));
            assert!(guard.forwarded.is_empty());
        }
        let mut guard = ForwardGuard::default();
        guard.enroll(PID, PGID, [FinalGroup], NativeExit::Exited(EXIT));
        guard
            .dispatch(
                FinalGroup,
                -PGID,
                libc::SIGKILL,
                |_| Ok(terminal),
                |selector, signal| {
                    assert_eq!((selector, signal), (-PGID, libc::SIGKILL));
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(guard.refusal, None);
        assert_eq!(guard.forwarded.len(), 1);
    }
}

mod cleanup {
    use super::*;
    use std::process::ExitStatus;
    use ObservationPhase::{AfterSignalAttempt, BeforeSignalAttempt};
    use Operation::{Observe, Reap, Signal};
    use Reply::{Observe as WaitReply, Reap as ReapReply, Signal as SignalReply};
    use SignalStep::{Direct, FinalGroup, InitialGroup};
    use WaitStage::{Confirmation as Confirm, RetirementEntry as Entry, Status};

    const RUNNING: WaitEvent = WaitEvent {
        pid: 0,
        code: 0,
        status: 0,
    };

    fn event(pid: libc::pid_t, code: i32, status: i32) -> WaitEvent {
        WaitEvent { pid, code, status }
    }

    fn scripted(
        replies: impl FnOnce(libc::pid_t) -> Vec<Reply>,
    ) -> (ProcessSupervisor, Context, libc::pid_t) {
        // The finite child supplies a real Child value. It is reaped here, and
        // all later owner operations are pure fixture replies.
        let mut child = Command::new("/usr/bin/true").spawn().unwrap();
        assert!(child.wait().unwrap().success());
        let pid = child.id() as libc::pid_t;
        let context = Context::script(replies(pid));
        (
            ProcessSupervisor {
                child,
                original_group: pid,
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
                fixture: Some(context.clone()),
            },
            context,
            pid,
        )
    }

    fn group(attempt: SignalStep, group: libc::pid_t) -> Operation {
        Signal(attempt, -group, libc::SIGKILL)
    }

    fn direct(pid: libc::pid_t) -> Operation {
        Signal(Direct, pid, libc::SIGKILL)
    }

    #[test]
    fn both_group_signals_use_saved_destination_and_direct_signal_is_independent() {
        let (mut supervisor, context, pid) = scripted(|pid| {
            vec![
                WaitReply(Ok(RUNNING)),
                SignalReply(Ok(())),
                SignalReply(Ok(())),
                WaitReply(Err(libc::EINTR)),
                WaitReply(Ok(event(pid, libc::CLD_KILLED, libc::SIGKILL))),
                SignalReply(Err(libc::ESRCH)),
                ReapReply(Ok(ExitStatus::from_raw(libc::SIGKILL))),
            ]
        });
        // Exercise independently differing identities without any current-group
        // query or native signal. The trace must retain this saved PGID.
        let saved_group = pid + 1;
        supervisor.original_group = saved_group;
        let report = supervisor.retire();
        assert_eq!(
            context.take_trace(),
            [
                Observe(Entry, pid, false),
                group(InitialGroup, saved_group),
                direct(pid),
                Observe(Confirm, pid, true),
                Observe(Confirm, pid, true),
                group(FinalGroup, saved_group),
                Reap(pid),
            ]
        );
        assert!(matches!(report.initial_group, SignalOutcome::Sent));
        assert!(matches!(report.direct, SignalOutcome::Sent));
        assert!(matches!(report.final_group, SignalOutcome::Missing));
        assert_eq!(
            report.observation,
            observed(NativeExit::Signaled(libc::SIGKILL), AfterSignalAttempt)
        );
        assert_eq!(reaped(&report).signal(), Some(libc::SIGKILL));
    }

    #[test]
    fn initial_missing_group_and_final_failure_are_independent_of_direct_refusal() {
        let (mut supervisor, context, pid) = scripted(|pid| {
            vec![
                WaitReply(Ok(RUNNING)),
                SignalReply(Err(libc::ESRCH)),
                SignalReply(Err(libc::EPERM)),
                WaitReply(Ok(event(pid, libc::CLD_EXITED, 23))),
                SignalReply(Err(libc::EIO)),
                ReapReply(Ok(ExitStatus::from_raw(23 << 8))),
            ]
        });
        let report = supervisor.retire();
        assert_eq!(
            context.take_trace(),
            [
                Observe(Entry, pid, false),
                group(InitialGroup, pid),
                direct(pid),
                Observe(Confirm, pid, false),
                group(FinalGroup, pid),
                Reap(pid),
            ]
        );
        assert!(matches!(report.initial_group, SignalOutcome::Missing));
        assert!(
            matches!(&report.direct, SignalOutcome::Failed(error) if error.raw_os_error() == Some(libc::EPERM))
        );
        assert!(
            matches!(&report.final_group, SignalOutcome::Failed(error) if error.raw_os_error() == Some(libc::EIO))
        );
        assert!(matches!(report.confirmation, Confirmation::Exited));
        assert_eq!(
            report.observation,
            observed(NativeExit::Exited(23), AfterSignalAttempt)
        );
        assert_eq!(reaped(&report).code(), Some(23));
    }

    #[test]
    fn stopped_child_requires_terminal_confirmation() {
        let (mut supervisor, context, pid) = scripted(|pid| {
            vec![
                WaitReply(Ok(RUNNING)),
                SignalReply(Err(libc::EIO)),
                SignalReply(Err(libc::EPERM)),
                WaitReply(Ok(event(pid, libc::CLD_STOPPED, libc::SIGSTOP))),
                WaitReply(Ok(event(pid, libc::CLD_EXITED, 17))),
                SignalReply(Ok(())),
                ReapReply(Ok(ExitStatus::from_raw(17 << 8))),
            ]
        });
        let pending = supervisor.retire();
        assert_eq!(
            context.take_trace(),
            [
                Observe(Entry, pid, false),
                group(InitialGroup, pid),
                direct(pid),
                Observe(Confirm, pid, false),
            ]
        );
        assert!(pending.observation.is_none());
        assert!(matches!(
            pending.outcome,
            RetirementOutcome::Pending(PendingReason::ExitUnconfirmed)
        ));
        assert!(matches!(pending.confirmation, Confirmation::Unconfirmed));
        assert!(matches!(pending.final_group, SignalOutcome::Skipped));
        assert!(
            matches!(pending.initial_group, SignalOutcome::Failed(error) if error.raw_os_error() == Some(libc::EIO))
        );

        let finished = supervisor.retire();
        assert_eq!(
            context.take_trace(),
            [
                Observe(Entry, pid, false),
                group(FinalGroup, pid),
                Reap(pid),
            ]
        );
        assert_eq!(
            finished.observation,
            observed(NativeExit::Exited(17), AfterSignalAttempt)
        );
        assert_eq!(reaped(&finished).code(), Some(17));
    }

    #[test]
    fn pending_status_preserves_first_observation_and_reap_progress() {
        let (mut supervisor, context, pid) = scripted(|pid| {
            vec![
                WaitReply(Ok(RUNNING)),
                SignalReply(Err(libc::EPERM)),
                SignalReply(Err(libc::EPERM)),
                WaitReply(Err(libc::EIO)),
                WaitReply(Ok(event(pid, libc::CLD_DUMPED, libc::SIGABRT))),
                WaitReply(Ok(event(pid, libc::CLD_DUMPED, libc::SIGABRT))),
                SignalReply(Err(libc::ESRCH)),
                ReapReply(Err(libc::EIO)),
                WaitReply(Ok(event(pid, libc::CLD_DUMPED, libc::SIGABRT))),
                ReapReply(Err(libc::EINTR)),
                ReapReply(Ok(ExitStatus::from_raw(21 << 8))),
            ]
        });
        let pending = supervisor.retire();
        assert!(
            matches!(&pending.outcome, RetirementOutcome::Pending(PendingReason::Wait(WaitFailure {
            stage: Confirm, error,
        })) if error.raw_os_error() == Some(libc::EIO))
        );
        assert!(
            matches!(pending.confirmation, Confirmation::Failed(error) if error.raw_os_error() == Some(libc::EIO))
        );
        assert!(pending.observation.is_none());
        assert_eq!(
            context.take_trace(),
            [
                Observe(Entry, pid, false),
                group(InitialGroup, pid),
                direct(pid),
                Observe(Confirm, pid, false),
            ]
        );

        let expected = observed(NativeExit::Signaled(libc::SIGABRT), AfterSignalAttempt);
        assert!(
            matches!(supervisor.status().unwrap(), ProcessStatus::Exited(exit) if Some(exit) == expected)
        );
        let pending = supervisor.retire();
        assert_eq!(pending.observation, expected);
        assert!(
            matches!(pending.outcome, RetirementOutcome::Pending(PendingReason::Wait(WaitFailure {
            stage: WaitStage::Reap, error
        })) if error.raw_os_error() == Some(libc::EIO))
        );
        assert!(
            matches!(supervisor.status().unwrap(), ProcessStatus::Exited(exit) if Some(exit) == expected)
        );
        assert_eq!(
            context.take_trace(),
            [
                Observe(Status, pid, false),
                Observe(Entry, pid, false),
                group(FinalGroup, pid),
                Reap(pid),
                Observe(Status, pid, false),
            ]
        );

        let finished = supervisor.retire();
        assert_eq!(context.take_trace(), [Reap(pid), Reap(pid)]);
        assert_eq!(finished.observation, expected);
        assert_eq!(reaped(&finished).code(), Some(21));
        for signal in [&finished.initial_group, &finished.direct] {
            assert!(
                matches!(signal, SignalOutcome::Failed(error) if error.raw_os_error() == Some(libc::EPERM))
            );
        }
        assert!(matches!(finished.confirmation, Confirmation::Exited));
        assert!(matches!(finished.final_group, SignalOutcome::Missing));
        for stored in [retired(supervisor.status().unwrap()), supervisor.retire()] {
            assert_eq!(reaped(&stored), reaped(&finished));
            assert_eq!(stored.observation, expected);
            assert_stored_stages(&stored, &finished);
        }
        drop(supervisor);
        assert!(context.take_trace().is_empty());
    }

    #[test]
    fn recoverable_entry_failure_before_any_signal_preserves_phase_and_skips_live_signals() {
        let (mut supervisor, context, pid) = scripted(|pid| {
            vec![
                WaitReply(Err(libc::EIO)),
                WaitReply(Ok(event(pid, libc::CLD_EXITED, 42))),
                SignalReply(Ok(())),
                ReapReply(Ok(ExitStatus::from_raw(42 << 8))),
            ]
        });
        let pending = supervisor.retire();
        assert!(
            matches!(pending.outcome, RetirementOutcome::Pending(PendingReason::Wait(WaitFailure {
            stage: Entry, error,
        })) if error.raw_os_error() == Some(libc::EIO))
        );
        assert!(matches!(pending.confirmation, Confirmation::Skipped));
        assert_eq!(context.take_trace(), [Observe(Entry, pid, false)]);
        let finished = supervisor.retire();
        assert_eq!(
            context.take_trace(),
            [
                Observe(Entry, pid, false),
                group(FinalGroup, pid),
                Reap(pid)
            ]
        );
        assert_eq!(
            finished.observation,
            observed(NativeExit::Exited(42), BeforeSignalAttempt)
        );
        assert!(matches!(finished.initial_group, SignalOutcome::Skipped));
        assert!(matches!(finished.direct, SignalOutcome::Skipped));
        assert_eq!(reaped(&finished).code(), Some(42));
    }

    #[test]
    fn terminal_observation_needs_fresh_confirm_final_signal_and_reap_on_drop() {
        let (mut supervisor, context, pid) = scripted(|pid| {
            vec![
                WaitReply(Ok(event(pid, libc::CLD_EXITED, 37))),
                WaitReply(Ok(event(pid, libc::CLD_EXITED, 37))),
                SignalReply(Ok(())),
                ReapReply(Ok(ExitStatus::from_raw(37 << 8))),
            ]
        });
        assert!(
            matches!(supervisor.status().unwrap(), ProcessStatus::Exited(exit)
            if Some(exit) == observed(NativeExit::Exited(37), BeforeSignalAttempt))
        );
        assert_eq!(context.take_trace(), [Observe(Status, pid, false)]);
        drop(supervisor);
        assert_eq!(
            context.take_trace(),
            [
                Observe(Entry, pid, false),
                group(FinalGroup, pid),
                Reap(pid)
            ]
        );
    }

    #[test]
    fn exit_decoder_recognizes_only_owned_terminal_events() {
        let pid = 42;
        for (event, expected) in [
            (RUNNING, None),
            (event(pid, libc::CLD_STOPPED, libc::SIGSTOP), None),
            (event(pid, libc::CLD_EXITED, 7), Some(NativeExit::Exited(7))),
            (
                event(pid, libc::CLD_KILLED, libc::SIGTERM),
                Some(NativeExit::Signaled(libc::SIGTERM)),
            ),
            (
                event(pid, libc::CLD_DUMPED, libc::SIGABRT),
                Some(NativeExit::Signaled(libc::SIGABRT)),
            ),
        ] {
            assert_eq!(event.terminal_exit(pid).unwrap(), expected);
        }
        assert_eq!(
            event(pid + 1, libc::CLD_EXITED, 7)
                .terminal_exit(pid)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn native_echild_at_each_wait_boundary_is_stored_and_stops_all_operations() {
        for stage in [Status, Entry, Confirm, WaitStage::Reap] {
            let (mut supervisor, context, pid) = scripted(|pid| match stage {
                Status => vec![
                    WaitReply(Ok(event(pid, libc::CLD_EXITED, 7))),
                    WaitReply(Err(libc::ECHILD)),
                ],
                Entry => vec![
                    WaitReply(Ok(event(pid, libc::CLD_EXITED, 7))),
                    WaitReply(Err(libc::ECHILD)),
                ],
                Confirm => vec![
                    WaitReply(Ok(RUNNING)),
                    SignalReply(Ok(())),
                    SignalReply(Ok(())),
                    WaitReply(Err(libc::ECHILD)),
                ],
                WaitStage::Reap => vec![
                    WaitReply(Ok(event(pid, libc::CLD_EXITED, 7))),
                    WaitReply(Ok(event(pid, libc::CLD_EXITED, 7))),
                    SignalReply(Err(libc::ESRCH)),
                    ReapReply(Err(libc::ECHILD)),
                ],
            });
            let expected = if stage == Confirm {
                None
            } else {
                assert!(matches!(
                    supervisor.status().unwrap(),
                    ProcessStatus::Exited(_)
                ));
                assert_eq!(context.take_trace(), [Observe(Status, pid, false)]);
                observed(NativeExit::Exited(7), BeforeSignalAttempt)
            };
            let loss = if stage == Status {
                retired(supervisor.status().unwrap())
            } else {
                supervisor.retire()
            };
            let expected_trace = match stage {
                Status => vec![Observe(Status, pid, false)],
                Entry => vec![Observe(Entry, pid, false)],
                Confirm => vec![
                    Observe(Entry, pid, false),
                    group(InitialGroup, pid),
                    direct(pid),
                    Observe(Confirm, pid, true),
                ],
                WaitStage::Reap => vec![
                    Observe(Entry, pid, false),
                    group(FinalGroup, pid),
                    Reap(pid),
                ],
            };
            assert_eq!(context.take_trace(), expected_trace);
            let RetirementOutcome::Lost(failure) = &loss.outcome else {
                panic!("{loss:?}")
            };
            assert_eq!(failure.stage, stage);
            assert_eq!(failure.error.raw_os_error(), Some(libc::ECHILD));
            assert_eq!(loss.observation, expected);
            if stage == Confirm {
                assert!(matches!(loss.initial_group, SignalOutcome::Sent));
                assert!(matches!(loss.direct, SignalOutcome::Sent));
                assert!(matches!(
                    &loss.confirmation,
                    Confirmation::Failed(error) if Arc::ptr_eq(error, &failure.error)
                ));
                assert!(matches!(loss.final_group, SignalOutcome::Skipped));
            }
            for stored in [retired(supervisor.status().unwrap()), supervisor.retire()] {
                let RetirementOutcome::Lost(stored_failure) = &stored.outcome else {
                    panic!("{stored:?}")
                };
                assert_eq!(stored_failure.stage, stage);
                assert!(Arc::ptr_eq(&failure.error, &stored_failure.error));
                assert_eq!(stored.observation, expected);
                assert_stored_stages(&stored, &loss);
            }
            drop(supervisor);
            assert!(context.take_trace().is_empty());
        }
    }
}
