//! Checks the supervisor's system calls by defining the libc functions it uses.
#![cfg(all(
    feature = "process-supervisor",
    feature = "test-support",
    any(target_os = "linux", target_os = "macos")
))]

#[path = "supervisor_native/fixture.rs"]
mod fixture;
#[path = "lifetime.rs"]
mod lifetime;
#[path = "supervisor_native/observe.rs"]
mod observe;

use anyhow::{Context, Result};
use fixture::{Independent, Leader, EXIT};
use libc::{c_int, id_t, pid_t};
use observe::{Call, Event, Guard, OBSERVE, PEEK};
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};
use yinz_plugin_protocol::supervisor::{
    Confirmation, ExitObservation, NativeExit, ObservationPhase, ProcessStatus, ProcessSupervisor,
    Retirement, RetirementOutcome, SignalOutcome, SpawnedRunner,
};

#[derive(Clone, Copy)]
enum Entry {
    Retire,
    Drop,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Start {
    Live,
    NaturalUnobserved,
    NaturalObserved,
}

impl Start {
    fn expected_exit(self) -> NativeExit {
        match self {
            Self::Live => NativeExit::Signaled(libc::SIGKILL),
            Self::NaturalUnobserved | Self::NaturalObserved => NativeExit::Exited(EXIT),
        }
    }

    fn observation(self) -> ExitObservation {
        ExitObservation {
            exit: self.expected_exit(),
            phase: if self == Self::Live {
                ObservationPhase::AfterSignalAttempt
            } else {
                ObservationPhase::BeforeSignalAttempt
            },
        }
    }
}

#[test]
fn retire_live() -> Result<()> {
    exercise(Entry::Retire, Start::Live)
}

#[test]
fn retire_natural_unobserved() -> Result<()> {
    exercise(Entry::Retire, Start::NaturalUnobserved)
}

#[test]
fn retire_natural_observed() -> Result<()> {
    exercise(Entry::Retire, Start::NaturalObserved)
}

#[test]
fn drop_live() -> Result<()> {
    exercise(Entry::Drop, Start::Live)
}

#[test]
fn drop_natural_unobserved() -> Result<()> {
    exercise(Entry::Drop, Start::NaturalUnobserved)
}

#[test]
fn drop_natural_observed() -> Result<()> {
    exercise(Entry::Drop, Start::NaturalObserved)
}

fn exercise(entry: Entry, start: Start) -> Result<()> {
    observe::prepare();
    let directory = tempfile::tempdir().context("create native supervisor fixture directory")?;
    let path = directory.path().join("runner");
    yinz_test_support::write_warm_script(&path, fixture::SCRIPT);
    let deadline = Instant::now() + Duration::from_secs(35);
    let mut command = Command::new(&path);
    command.arg("leader");

    // Declaration order keeps the native guard armed through owner destruction,
    // including on setup failure and unwind, before independent teardown starts.
    let mut leader = Leader::prepare(&mut command)?;
    let mut member;
    let mut sentinel;
    let guard = Guard::arm();
    let spawned = ProcessSupervisor::spawn(command);
    let SpawnedRunner {
        mut supervisor,
        mut pipes,
    } = match spawned {
        Ok(runner) => runner,
        Err(error) => {
            // A pipe setup error can itself carry a pending cleanup owner.
            let failure = anyhow::anyhow!("spawn public supervisor: {error:?}");
            drop(error);
            return Err(failure);
        },
    };

    let pid = leader.ready(deadline)?;
    fixture::exchange(&mut pipes, deadline)?;
    member = Independent::spawn(&path, Some(pid))?;
    member.verify_ready(Some(pid), deadline)?;
    sentinel = Independent::spawn(&path, None)?;
    sentinel.verify_ready(None, deadline)?;
    assert_ne!(sentinel.pid(), pid);
    guard.enroll(pid, pid, member.pid(), start.expected_exit());

    if start != Start::Live {
        leader.request_exit(deadline)?;
        assert_eq!(
            fixture::await_terminal(pid, deadline).context("observe gated natural exit")?,
            start.expected_exit(),
        );
    }
    assert_eq!(observe::peek(member.pid()), Ok(None));
    if start == Start::NaturalObserved {
        for _ in 0..2 {
            let status = supervisor
                .status()
                .context("read public natural exit status")?;
            assert!(
                matches!(status, ProcessStatus::Exited(exit) if exit == start.observation()),
                "{status:?}",
            );
            assert_eq!(observe::peek(member.pid()), Ok(None));
            assert_eq!(observe::group_of(member.pid()), Ok(pid));
        }
    }
    let before = guard.trace();
    assert!(
        before.iter().all(|event| matches!(
            event, Event::Observe { kind: libc::P_PID, id, flags: PEEK, .. } if *id == pid as id_t
        )),
        "unexpected operations before retirement: {before:?}"
    );
    if start == Start::Live {
        assert_eq!(observe::peek(pid), Ok(None));
    }

    match entry {
        Entry::Retire => {
            let report = supervisor.retire();
            leader.verify_reaped(pid);
            let trace = guard.trace();
            let calls = check_trace(start, pid, member.pid(), &trace[before.len()..]);
            check_report(&report, start, &calls);

            let status = supervisor.status().context("read retired public status")?;
            let ProcessStatus::Retired(cached) = status else {
                panic!("expected stored retirement, got {status:?}");
            };
            check_report(&cached, start, &calls);
            check_report(&supervisor.retire(), start, &calls);
            drop(supervisor);
            assert_eq!(
                guard.trace(),
                trace,
                "completed owner made another native call"
            );
        },
        Entry::Drop => {
            drop(supervisor);
            leader.verify_reaped(pid);
            check_trace(start, pid, member.pid(), &guard.trace()[before.len()..]);
        },
    }

    assert_eq!(member.reap(deadline)?.signal(), Some(libc::SIGKILL));
    sentinel.ping(deadline)?;
    sentinel.request_exit(deadline)?;
    assert_eq!(sentinel.reap(deadline)?.code(), Some(EXIT));
    Ok(())
}

struct GroupCalls {
    initial: Option<Call>,
    direct: Option<Call>,
    final_group: Call,
}

fn check_trace(start: Start, pid: pid_t, member: pid_t, trace: &[Event]) -> GroupCalls {
    // The owner retries EINTR. Check the same PID and options for retries below.
    let mut events = trace.iter().copied();
    check_wait_observation(&mut events, pid, PEEK);
    let (initial, direct) = if start == Start::Live {
        let initial = check_signal(events.next(), -pid, start, false, None);
        assert_eq!(
            initial.returned, 0,
            "initial group includes a live member: {trace:?}"
        );
        let direct = check_signal(events.next(), pid, start, false, None);
        let flags = if direct.returned == 0 { OBSERVE } else { PEEK };
        check_wait_observation(&mut events, pid, flags);
        (Some(initial), Some(direct))
    } else {
        (None, None)
    };
    let live_member = (start != Start::Live).then_some(member);
    let final_group = check_signal(events.next(), -pid, start, true, live_member);
    if live_member.is_some() {
        assert_eq!(
            final_group.returned, 0,
            "final group includes a live member: {trace:?}"
        );
    }
    loop {
        match events.next() {
            Some(Event::Reap {
                pid: waited,
                flags: 0,
                call,
            }) if waited == pid => {
                if call.returned == pid {
                    break;
                }
                assert!(
                    call.returned == -1 && call.errno == libc::EINTR,
                    "reap: {call:?}"
                );
            },
            event => panic!("expected consuming wait for {pid}, got {event:?} in {trace:?}"),
        }
    }
    assert!(
        events.next().is_none(),
        "unexpected calls after reap: {trace:?}"
    );
    GroupCalls {
        initial,
        direct,
        final_group,
    }
}

fn check_wait_observation(
    events: &mut impl Iterator<Item = Event>,
    pid: pid_t,
    expected_flags: c_int,
) {
    loop {
        match events.next() {
            Some(Event::Observe {
                kind: libc::P_PID,
                id,
                flags,
                call,
            }) if id == pid as id_t && flags == expected_flags => {
                if call.returned == 0 {
                    return;
                }
                assert!(
                    call.returned == -1 && call.errno == libc::EINTR,
                    "observe: {call:?}"
                );
            },
            event => panic!(
                "expected non-reaping wait for {pid} with flags {expected_flags:#x}, got {event:?}"
            ),
        }
    }
}

fn check_signal(
    event: Option<Event>,
    expected_selector: pid_t,
    start: Start,
    final_group: bool,
    expected_member: Option<pid_t>,
) -> Call {
    let Some(Event::Signal {
        selector,
        leader,
        live_member,
        call,
    }) = event
    else {
        panic!("expected forwarded signal to {expected_selector}, got {event:?}");
    };
    assert_eq!(selector, expected_selector);
    assert_eq!(live_member, expected_member);
    if final_group || leader.is_some() {
        assert_eq!(leader, Some(start.expected_exit()));
    }
    assert!(matches!(call.returned, 0 | -1), "{call:?}");
    call
}

fn check_report(report: &Retirement, start: Start, calls: &GroupCalls) {
    assert_eq!(report.observation, Some(start.observation()));
    assert!(
        matches!(report.confirmation, Confirmation::Exited),
        "{report:?}"
    );
    check_outcome(&report.initial_group, calls.initial);
    check_outcome(&report.direct, calls.direct);
    // A terminal-only group may have a different native result on Darwin.
    check_outcome(&report.final_group, Some(calls.final_group));
    let RetirementOutcome::Reaped(status) = report.outcome else {
        panic!("expected a reaped disposition: {report:?}");
    };
    check_exit(status, start.expected_exit());
}

fn check_exit(status: ExitStatus, expected: NativeExit) {
    match expected {
        NativeExit::Exited(code) => assert_eq!(status.code(), Some(code)),
        NativeExit::Signaled(signal) => assert_eq!(status.signal(), Some(signal)),
    }
}

fn check_outcome(outcome: &SignalOutcome, call: Option<Call>) {
    match (outcome, call) {
        (SignalOutcome::Skipped, None)
        | (SignalOutcome::Sent, Some(Call { returned: 0, .. }))
        | (
            SignalOutcome::Missing,
            Some(Call {
                returned: -1,
                errno: libc::ESRCH,
            }),
        ) => {},
        (
            SignalOutcome::Failed(error),
            Some(Call {
                returned: -1,
                errno,
            }),
        ) => {
            assert_ne!(errno, libc::ESRCH);
            assert_eq!(error.raw_os_error(), Some(errno));
        },
        _ => panic!("public signal outcome {outcome:?} differs from native call {call:?}"),
    }
}
