use super::fixture::*;
use super::*;
use crate::supervisor::{
    fixture::{
        assert_consumed, assert_private_running, assert_reaped, assert_reserved_exit, Config,
        GuardRefusal, Independent, NativeWait, Operation, EXIT, GATE_LOOP, READY,
    },
    *,
};
use std::{cell::Cell, error::Error, os::unix::process::ExitStatusExt, rc::Rc, time::Duration};
use Action::*;
use Event::*;

const FIRST: &[u8] = b"abcdefghi";
const NEXT: &[u8] = b"next";
const LIVE: &[u8] = b"live-prefix\n";
fn pair() -> Vec<u8> {
    [wire(FIRST), wire(NEXT)].concat()
}
fn frame(e: &ExchangeError) -> &FrameError {
    let ExchangeError::Frame(error) = e else {
        panic!("{e:?}")
    };
    error
}
fn epipe(e: &ExchangeError) {
    let FrameError::Write(err) = frame(e) else {
        panic!("{e:?}")
    };
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    assert_eq!(err.raw_os_error(), Some(libc::EPIPE));
}
fn truncated(e: &ExchangeError, header: bool) {
    let err = match frame(e) {
        FrameError::ReadHeader(err) if header => err,
        FrameError::ReadBody(err) if !header => err,
        other => panic!("{other:?}"),
    };
    assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
}
fn exit(e: &ExchangeError) {
    assert!(
        matches!(e, ExchangeError::Exited(NativeExit::Exited(EXIT))),
        "{e:?}"
    );
}
fn finish(c: &mut Case) {
    let error = c.receive().unwrap_err();
    same(&c.terminal().primary, &error);
    same(&error, &c.stored());
}
fn ordered(c: &mut Case) {
    assert_eq!(c.receive().unwrap(), FIRST);
    assert_eq!(c.trace().stdout(), wire(FIRST).len());
    readable(&c.x);
    assert_eq!(c.receive().unwrap(), NEXT);
    finish(c);
}
fn cleaned(c: &mut Case) {
    c.w.exit();
    exit(&c.receive().unwrap_err());
    c.exited();
}
fn member(dir: &tempfile::TempDir) -> std::path::PathBuf {
    let path = dir.path().join("member");
    yinz_test_support::write_warm_script(&path, &format!("{READY}\n{GATE_LOOP}"));
    path
}

#[test]
fn exchange_setup_error_keeps_guarded_owner() {
    let stage = PipeStage {
        stream: PipeStream::Stdout,
        operation: PipeOperation::SetFlags,
    };
    for mode in 0..3 {
        let (w, result) = spawn(
            Config {
                pipe_fault: Some((stage, libc::EINVAL)),
                fail_reap_once: mode != 0,
                ..Config::cleanup_live()
            },
            64,
            45,
        );
        let Err(SetupError::Pipe(mut error)) = result else {
            panic!("missing setup failure")
        };
        assert_eq!(error.stage, stage);
        assert_eq!(error.source.raw_os_error(), Some(libc::EINVAL));
        w.guard.assert_pipes_closed_while_live();
        let killed = NativeExit::Signaled(libc::SIGKILL);
        if mode == 0 {
            assert!(error.pending.is_none());
            check_report(&w, &error.cleanup, killed);
        } else {
            pending(&error.cleanup, WaitStage::Reap);
            w.witness(killed);
            assert_eq!(error.cleanup.observation.unwrap().exit, killed);
            w.guard.context.take_trace();
            if mode == 1 {
                let report = error.pending.as_mut().unwrap().retry();
                check_report(&w, &report, killed);
            }
            drop(error);
            assert_eq!(w.guard.context.take_trace(), [Operation::Reap(w.pid)]);
        }
        assert_reaped(w.pid);
    }
}

#[test]
fn fixture_children_self_terminate_at_lifetime_bound() {
    let directory = tempfile::tempdir().unwrap();
    let path = member(&directory);
    let alarm = NativeExit::Signaled(libc::SIGALRM);
    let (w, peer) = spawn(Config::terminal(alarm), 64, 3);
    let mut x = peer.unwrap();
    let mut child = Independent::bounded_member(&path, w.pid, future(), 1).unwrap();
    child.ping();
    assert_eq!(child.reap().signal(), Some(libc::SIGALRM));
    assert_reaped(child.pid());
    w.witness(alarm);
    assert!(
        matches!(x.receive(future(),&Interrupt::default()),Err(ExchangeError::Exited(e)) if e==alarm)
    );
    check_report(&w, &x.terminal().unwrap().retirement, alarm);
    assert_reaped(w.pid);
}

#[test]
fn split_frames_and_local_rejection_preserve_stream() {
    let mut c = Case::cap(natural(), 9);
    let pid = c.w.pid;
    let interrupted = Interrupt::default();
    interrupted.interrupt();
    assert!(matches!(
        frame(
            &c.x.send(&[0; 10], Instant::now(), &interrupted)
                .unwrap_err()
        ),
        FrameError::PayloadTooLarge { max_payload_len: 9 }
    ));
    assert_eq!(c.trace(), Trace::default());
    let mut ptr = 0;
    c.on(move |_, _, _, t, e| match e {
        Write(0, bytes) if t.writes.len() == 1 => {
            assert_eq!(bytes, 9u32.to_be_bytes());
            ptr = bytes.as_ptr() as usize;
            Limit(2)
        },
        Write(2, bytes) => {
            assert_eq!(bytes, [0, 9]);
            assert_eq!(bytes.as_ptr() as usize, ptr + 2);
            Pass
        },
        Write(4, _) if t.writes.len() == 3 => Limit(2),
        Write(6, bytes) if t.writes.len() == 4 => {
            assert_eq!(bytes, &FIRST[2..]);
            Error(libc::EINTR)
        },
        _ => Pass,
    });
    c.send(FIRST).unwrap();
    assert_eq!(
        c.trace().written,
        [Ok(2), Ok(2), Ok(2), Err(libc::EINTR), Ok(7)]
    );
    c.w.check(&wire(FIRST));
    c.on(|_, _, _, _, _| Pass);
    for b in [&b"\xff\0x"[..], b""] {
        c.send(b).unwrap();
        c.w.check(&wire(b));
    }
    assert_eq!(pid, c.w.pid);
    c.w.out(&pair()[..2]);
    c.on(|x, w, _, t, e| match e {
        Committed(2) if x.cursor.used == 2 => {
            w.out(&pair()[2..6]);
            Pass
        },
        Committed(2) if x.cursor.body == b"ab" => {
            w.out(&pair()[6..]);
            Pass
        },
        Read(_) if t.reads.len() == 2 => Error(libc::EINTR),
        _ => Pass,
    });
    assert_eq!(c.receive().unwrap(), FIRST);
    assert_eq!(
        c.trace().results,
        [Ok(2), Err(libc::EINTR), Ok(2), Ok(2), Ok(7)]
    );
    readable(&c.x);
    assert_eq!(c.receive().unwrap(), NEXT);
    c.w.out(&wire(b""));
    assert!(c.receive().unwrap().is_empty());
    cleaned(&mut c);
}

#[derive(Clone, Copy, PartialEq)]
enum Fault {
    Cap,
    Reserve,
    Header,
    Body,
    Invalid,
}
fn sticky(fault: Fault) {
    let mut c = Case::cap(Config::cleanup_live(), 8);
    let mut data = pair();
    if fault != Fault::Cap {
        data[3] = 8;
        data.remove(12);
    }
    let split = match fault {
        Fault::Header => 2,
        Fault::Body => 6,
        Fault::Invalid => 0,
        _ => data.len(),
    };
    if split > 0 {
        c.w.out(&data[..split]);
    }
    c.on(move |x, w, _, t, e| match (fault, e) {
        (Fault::Reserve, Reserve(8)) => Overflow,
        (Fault::Header | Fault::Body, Read(_)) if t.stdout() == split => {
            if fault == Fault::Body {
                assert_eq!(x.cursor.length, Some(8));
                assert_eq!(x.cursor.body, b"ab");
            }
            w.out(&data[split..]);
            readable(x);
            Error(libc::EIO)
        },
        (Fault::Invalid, Poll(..)) => {
            assert_eq!(t.results, [Err(libc::EAGAIN)]);
            w.out(&data);
            readable(x);
            Invalid(PipeStream::Stdout)
        },
        _ => Pass,
    });
    let error = c.receive().unwrap_err();
    c.killed();
    let t = c.trace();
    let expected = match fault {
        Fault::Cap => {
            assert!(matches!(
                frame(&error),
                FrameError::PayloadTooLarge { max_payload_len: 8 }
            ));
            (4, 1, 0)
        },
        Fault::Reserve => {
            assert!(matches!(frame(&error), FrameError::ReadReserve(_)));
            (4, 1, 1)
        },
        Fault::Header => {
            assert!(
                matches!(frame(&error),FrameError::ReadHeader(e) if e.raw_os_error()==Some(libc::EIO))
            );
            (2, 0, 0)
        },
        Fault::Body => {
            assert!(
                matches!(frame(&error),FrameError::ReadBody(e) if e.raw_os_error()==Some(libc::EIO))
            );
            (6, 1, 1)
        },
        Fault::Invalid => {
            assert!(matches!(
                error,
                ExchangeError::InvalidDescriptor(PipeStream::Stdout)
            ));
            assert!(error.source().is_none());
            assert_eq!(t.polls.len(), 1);
            assert_eq!(t.polls[0].2, Ok(1));
            assert_eq!(t.polls[0].3, [libc::POLLNVAL, 0]);
            (0, 0, 0)
        },
    };
    assert_eq!((t.stdout(), t.decodes, t.reserves.len()), expected);
    assert_eq!(t.injected, usize::from(fault != Fault::Cap));
    assert_eq!(
        t.reads.len(),
        match fault {
            Fault::Header => 2,
            Fault::Body => 3,
            _ => 1,
        }
    );
    assert!(c.x.output.is_none() && c.x.cursor.used == 0);
    same(c.x.inbound_error().unwrap(), &error);
    same(&error, &c.stored());
}
#[test]
fn reserve_failure_closes_parser_on_repeat() {
    sticky(Fault::Reserve)
}
#[test]
fn header_read_failure_closes_parser_on_repeat() {
    sticky(Fault::Header)
}
#[test]
fn body_read_failure_closes_parser_on_repeat() {
    sticky(Fault::Body)
}
#[test]
fn stdout_pollnval_closes_parser_on_repeat() {
    sticky(Fault::Invalid)
}
#[test]
fn positive_poll_invalid_descriptor_distinguishes_syscall_error() {
    let mut c = Case::new(Config::cleanup_live());
    c.on(|_, _, _, _, e| {
        if matches!(e, Poll(..)) {
            Invalid(PipeStream::Stderr)
        } else {
            Pass
        }
    });
    let error = c.receive().unwrap_err();
    assert!(matches!(
        error,
        ExchangeError::InvalidDescriptor(PipeStream::Stderr)
    ));
    assert!(error.source().is_none() && c.x.stderr.is_none() && c.x.inbound_error().is_none());
    c.killed();
    let t = c.trace();
    assert_eq!(t.results, [Err(libc::EAGAIN)]);
    assert_eq!(t.polls.len(), 1);
    assert_eq!(t.polls[0].2, Ok(1));
    assert_eq!(t.polls[0].3, [0, libc::POLLNVAL]);
    assert!(t.order.ends_with(&["polled", "retire"]));
    sticky(Fault::Invalid)
}
#[test]
fn inbound_limits_and_transport_causes() {
    for fault in [Fault::Cap, Fault::Reserve, Fault::Header, Fault::Body] {
        sticky(fault);
    }
    let mut c = Case::new(Config::cleanup_live());
    c.on(|_, _, _, _, e| {
        if matches!(e, Poll(..)) {
            Error(libc::EIO)
        } else {
            Pass
        }
    });
    assert!(matches!(c.receive(),Err(ExchangeError::Poll(e)) if e.raw_os_error()==Some(libc::EIO)));
    c.killed();
    assert_eq!(c.trace().polls[0].2, Err(libc::EIO));
    let mut c = Case::new(Config::cleanup_live());
    c.w.out(&pair());
    c.on(|_, _, _, _, e| {
        if matches!(e, Write(..)) {
            Error(libc::EIO)
        } else {
            Pass
        }
    });
    assert!(
        matches!(frame(&c.send(FIRST).unwrap_err()),FrameError::Write(e) if e.raw_os_error()==Some(libc::EIO))
    );
    c.killed();
    ordered(&mut c);
}

fn pending(r: &Retirement, stage: WaitStage) {
    assert!(
        matches!(&r.outcome,RetirementOutcome::Pending(PendingReason::Wait(f)) if f.stage==stage && f.error.raw_os_error()==Some(libc::EIO))
    );
}

#[test]
fn native_exit_reaps_before_available_replies() {
    let mut c = Case::new(natural());
    let directory = tempfile::tempdir().unwrap();
    let mut child =
        Independent::bounded_member(&member(&directory), c.w.pid, future(), 45).unwrap();
    child.ping();
    c.w.guard.require_live_member(child.pid());
    c.w.out(&pair()[..6]);
    c.on(|x, w, _, t, e| match e {
        Committed(2) if x.cursor.body == b"ab" => {
            assert!(!x.cursor.ready());
            w.out(&pair()[6..]);
            w.exit();
            readable(x);
            Pass
        },
        Read(_) if t.reads.len() == 3 => {
            assert_eq!(t.stdout(), 6);
            assert_reaped(w.pid);
            assert!(t.retired && t.polls.is_empty());
            Pass
        },
        _ => Pass,
    });
    assert_eq!(c.receive().unwrap(), FIRST);
    c.exited();
    assert_eq!(child.reap().signal(), Some(libc::SIGKILL));
    assert_eq!(c.trace().stdout(), 13);
    assert_eq!(c.receive().unwrap(), NEXT);
    finish(&mut c);
    let mut c = Case::new(natural());
    c.on(|_, w, _, t, e| {
        if matches!(e, Poll(..)) && t.polls.len() == 1 {
            w.out(&wire(FIRST));
        }
        Pass
    });
    assert_eq!(c.receive().unwrap(), FIRST);
    c.w.running();
    assert!(c.x.terminal().is_none());
    cleaned(&mut c);
    let mut c = Case::new(natural());
    c.w.exit();
    cleaned_exit(&mut c);
}

fn cleaned_exit(c: &mut Case) {
    exit(&c.receive().unwrap_err());
    c.exited();
    exit(&c.stored());
}

#[test]
fn staged_reply_reaps_before_first_receive_returns() {
    let mut c = Case::new(natural());
    c.w.out(&wire(FIRST));
    while !c.x.cursor.ready() {
        assert!(matches!(c.x.read_frame(), Ok(Progress::Continue)));
    }
    c.w.running();
    c.w.out(&wire(NEXT));
    c.w.exit();
    assert_eq!(c.receive().unwrap(), FIRST);
    c.exited();
    readable(&c.x);
    assert_eq!(c.trace().stdout(), 13);
    assert_eq!(c.receive().unwrap(), NEXT);
    finish(&mut c);
}

#[test]
fn live_idle_receive_reaps_after_quiet_timeout() {
    let mut c = Case::new(natural());
    let _out = c.w.hold(1);
    let _err = c.w.hold(2);
    c.on(|x, w, _, t, e| {
        if let Polled(_, _, Ok(0)) = e {
            assert_eq!(t.results, [Err(libc::EAGAIN)]);
            assert!(t.running > 0);
            w.exit();
            assert_eq!(mask(x.output.as_ref().unwrap()), 0);
            assert_eq!(mask(x.stderr.as_ref().unwrap()), 0);
        }
        Pass
    });
    cleaned_exit(&mut c);
    let trace = c.trace();
    assert_eq!(trace.polls.len(), 1);
    assert_eq!(trace.polls[0].2, Ok(0));
    assert!(trace
        .order
        .windows(4)
        .any(|w| w == ["polled", "status", "observed", "retire"]));
    assert_eq!(trace.results, [Err(libc::EAGAIN); 2]);
}

#[test]
fn idle_ready_poll_reaps_before_first_frame_read() {
    let mut c = Case::new(natural());
    let mut n = 0;
    c.on(move |x, w, _, t, e| {
        match e {
            Poll(_, _, _, _) if t.polls.len() == 2 => {
                assert_eq!(t.polls[0].2, Ok(0));
                assert_eq!(t.results, [Err(libc::EAGAIN); 2]);
                assert_eq!(t.status, t.running);
                n = t.reads.len();
                w.out(&pair());
                w.running();
            },
            Polled(streams, fds, Ok(1)) => {
                assert_eq!(streams[0], PipeStream::Stdout);
                assert_eq!(fds[0].revents, libc::POLLIN);
                assert_eq!(x.cursor.used, 0);
                w.exit();
                readable(x);
            },
            Status | Retire(..) if n > 0 => {
                assert_eq!(t.reads.len(), n);
                assert_eq!(t.decodes, 0);
                assert_eq!(x.cursor.used, 0);
            },
            Read(_) if n > 0 && t.reads.len() == n + 1 => {
                assert_reaped(w.pid);
                assert_eq!(x.cursor.used, 0);
                assert_eq!(t.native.last(), Some(&Operation::Reap(w.pid)));
                assert_eq!(t.polls.len(), 2);
            },
            _ => {},
        }
        Pass
    });
    assert_eq!(c.receive().unwrap(), FIRST);
    c.exited();
    let t = c.trace();
    assert_eq!(t.polls.len(), 2);
    assert_eq!(t.polls[1].2, Ok(1));
    assert_eq!(t.stdout(), 13);
    assert!(t
        .order
        .windows(4)
        .any(|s| s == ["polled", "status", "observed", "retire"]));
    readable(&c.x);
    assert_eq!(c.receive().unwrap(), NEXT);
    finish(&mut c);
}

#[test]
fn clean_reaped_quiet_stdout_stays_exhausted() {
    let mut c = Case::new(natural());
    let _writer = c.w.hold(1);
    c.w.out(&pair());
    c.w.exit();
    ordered(&mut c);
    c.exited();
    assert_eq!(c.trace().results.last(), Some(&Err(libc::EAGAIN)));
    assert!(c.x.output.is_none());
    exit(&c.stored());
}

#[test]
fn real_and_quiet_truncation_preserves_read_stage() {
    for held in [false, true] {
        for prefix in [2, 6] {
            let mut c = Case::new(natural());
            let _writer = held.then(|| c.w.hold(1));
            c.w.out(&pair()[..prefix]);
            c.w.exit();
            let error = c.receive().unwrap_err();
            truncated(&error, prefix == 2);
            c.exited();
            assert_eq!(
                c.trace().results.last().copied(),
                Some(if held { Err(libc::EAGAIN) } else { Ok(0) })
            );
            same(&error, &c.stored());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Due {
    Token,
    Time,
    Both,
}
impl Due {
    fn deadline(self) -> Instant {
        if self == Self::Token {
            future()
        } else {
            soon()
        }
    }
    fn trip(self, token: &Interrupt, deadline: Instant) {
        if self != Self::Time {
            token.interrupt();
        }
        if self != Self::Token {
            expire(deadline);
        }
    }
    fn check(self, error: &ExchangeError) {
        assert!(
            matches!(
                (self, error),
                (Self::Time, ExchangeError::Deadline)
                    | (Self::Token | Self::Both, ExchangeError::Interrupted)
            ),
            "{self:?}: {error:?}"
        );
    }
}
const CONTROLS: [Due; 3] = [Due::Token, Due::Time, Due::Both];

fn unfinished(send: bool) {
    for (due, late) in CONTROLS
        .into_iter()
        .map(|d| (d, false))
        .chain([(Due::Token, true)])
    {
        let mut c = Case::new(natural());
        let _writer = c.w.hold(1);
        if !send {
            c.w.out(&pair()[..2]);
        }
        let deadline = due.deadline();
        c.on(move |x, w, token, t, e| {
            match e {
                Written(0, Ok(4)) | Committed(2) => {
                    assert!(t.running > 0);
                    if !late {
                        w.exit();
                    }
                    due.trip(token, deadline);
                },
                Retire(primary, None) => {
                    due.check(primary);
                    if late {
                        w.running();
                        w.exit();
                    }
                    if !send {
                        assert_eq!(x.cursor.used, 2);
                    }
                    assert_eq!(t.running + usize::from(!late), t.status);
                },
                _ => {},
            }
            Pass
        });
        let error = if send {
            c.x.send(FIRST, deadline, &c.token).unwrap_err()
        } else {
            c.x.receive(deadline, &c.token).unwrap_err()
        };
        due.check(&error);
        c.exited();
        let t = c.trace();
        assert!(!t.closure && t.polls.is_empty());
        assert_eq!(t.writes.len() + t.reads.len(), 1);
    }
}
#[test]
fn ordinary_live_send_control_precedes_observable_exit() {
    unfinished(true)
}
#[test]
fn ordinary_live_receive_control_precedes_observable_exit() {
    unfinished(false)
}

fn complete(send: bool, empty: bool, race: bool) {
    let mut c = Case::new(natural());
    let payload = if empty { b"".as_slice() } else { FIRST };
    if !send {
        c.w.out(&wire(payload));
    }
    let deadline = if race { soon() } else { future() };
    c.on(move |x, w, token, t, e| {
        let admission =
            matches!(e, Write(4, _) | Read(_)) && (send || empty || x.cursor.length.is_some());
        if admission {
            assert!(t.running > 0 && !token.is_interrupted() && Instant::now() < deadline);
            w.running();
            if race {
                Due::Both.trip(token, deadline);
            }
        }
        if matches!(e, Written(4, Ok(9))) || matches!(e, Committed(_)) && x.cursor.ready() {
            if send {
                w.check(&wire(FIRST));
            }
            w.out(&wire(NEXT));
            w.exit();
        }
        Pass
    });
    if send {
        c.x.send(FIRST, deadline, &c.token).unwrap();
    } else {
        assert_eq!(c.x.receive(deadline, &c.token).unwrap(), payload);
    }
    c.exited();
    readable(&c.x);
    assert_eq!(c.token.is_interrupted(), race);
    if empty {
        assert_eq!(c.trace().decodes, 1);
        assert!(c.trace().reserves.is_empty());
        assert_eq!(c.trace().results, [Ok(4)]);
    }
    c.on(|_, _, _, _, _| Pass);
    assert_eq!(c.receive().unwrap(), NEXT);
    finish(&mut c);
}
#[test]
fn ordinary_live_final_write_completes_with_racing_controls() {
    complete(true, false, true)
}
#[test]
fn ordinary_live_final_read_completes_with_racing_controls() {
    complete(false, false, true)
}
#[test]
fn ordinary_live_empty_header_completes_with_racing_controls() {
    complete(false, true, true)
}
#[test]
fn final_send_reaps_before_return() {
    complete(true, false, false)
}

#[test]
fn quiet_receive_interrupts() {
    let mut c = Case::new(Config::cleanup_live());
    let _writers = [c.w.hold(1), c.w.hold(2)];
    let deadline = future();
    let start = Instant::now();
    c.on(move |_, w, token, _, e| {
        match e {
            Poll(streams, _, ms, d) => {
                assert_eq!(streams, [PipeStream::Stdout, PipeStream::Stderr]);
                assert_eq!(ms, 10);
                assert_eq!(d, deadline);
                token.clone().interrupt();
            },
            Retire(ExchangeError::Interrupted, None) => {
                w.running();
                assert!(start.elapsed() < Duration::from_secs(3));
            },
            _ => {},
        }
        Pass
    });
    assert!(matches!(
        c.x.receive(deadline, &c.token),
        Err(ExchangeError::Interrupted)
    ));
    assert_eq!(c.trace().polls.len(), 1);
    c.killed();
}

const BULK: usize = 4 * 1024 * 1024;
#[test]
fn blocked_send_resumes_or_retires_on_control() {
    for due in [None, Some(Due::Token), Some(Due::Time)] {
        let mut c = Case::cap(
            if due.is_none() {
                natural()
            } else {
                Config::cleanup_live()
            },
            BULK,
        );
        let payload = vec![b'x'; BULK];
        let deadline = due.map_or_else(future, Due::deadline);
        c.on(move |_, w, token, t, e| {
            if let Poll(..) = e
                && t.polls.len() == 1
            {
                assert!(t.accepted() > 4 && t.accepted() < BULK);
                assert_eq!(t.written.last(), Some(&Err(libc::EAGAIN)));
                if let Some(control) = due {
                    w.out(&pair());
                    control.trip(token, deadline);
                } else {
                    w.request(&format!("bulk {BULK}"));
                }
            }
            Pass
        });
        let result = c.x.send(&payload, deadline, &c.token);
        assert!(c.trace().written[1].is_ok_and(|n| n > 0 && n < BULK));
        assert!(!c.trace().polls.is_empty());
        if let Some(control) = due {
            control.check(&result.unwrap_err());
            c.killed();
            c.refused();
            ordered(&mut c);
        } else {
            result.unwrap();
            assert_eq!(c.w.count(), BULK + 4);
            cleaned(&mut c);
        }
    }
}

#[test]
fn neutral_eintr_retry_keeps_original_deadline() {
    for kind in 0..3 {
        let mut c = Case::new(Config::cleanup_live());
        c.w.close(2);
        if kind != 1 {
            c.w.out(&pair()[..2]);
        }
        let deadline = soon();
        c.on(move |x, w, _, t, e| {
            if matches!((kind,e),(0,Read(_)) if t.stdout()==2)
                || matches!((kind, e), (1, Write(4, _)) | (2, Poll(..)))
            {
                assert!(x.stderr.is_none());
                assert_eq!(x.cursor.used, if kind == 1 { 0 } else { 2 });
                w.running();
                w.out(&pair()[if kind == 1 { 0 } else { 2 }..]);
                expire(deadline);
                return Error(libc::EINTR);
            }
            Pass
        });
        let err = if kind == 1 {
            c.x.send(FIRST, deadline, &c.token).unwrap_err()
        } else {
            c.x.receive(deadline, &c.token).unwrap_err()
        };
        Due::Time.check(&err);
        c.killed();
        let log = c.trace();
        assert_eq!(log.injected, 1);
        assert_eq!(log.reads.len() + log.writes.len(), 2);
        assert_eq!(log.polls.len(), usize::from(kind == 2));
        c.on(|_, _, _, _, _| Pass);
        ordered(&mut c);
    }
}

fn broken(c: &mut Case, deadline: Instant) {
    let error = c.x.send(NEXT, deadline, &c.token).unwrap_err();
    epipe(&error);
    same(&error, &c.terminal().primary);
    assert!(c.x.input.is_none());
    assert_eq!(c.trace().written.last(), Some(&Err(libc::EPIPE)));
}
fn wait(c: &Case) -> &ExchangeError {
    c.terminal().closure.as_ref().unwrap()
}

#[test]
fn neutral_eof_and_epipe_wait_preserve_causes() {
    let mut c = Case::new(natural());
    c.w.close(1);
    c.w.request("eof");
    cleaned_exit(&mut c);
    exit(wait(&c));
    assert_eq!(c.x.diagnostics(), b"late");
    for due in [None, Some(Due::Token), Some(Due::Time)] {
        let mut c = Case::new(if due.is_none() {
            natural()
        } else {
            Config::cleanup_live()
        });
        c.w.close(0);
        c.w.out(&pair());
        let deadline = due.map_or_else(future, Due::deadline);
        c.on(move |x, w, token, t, e| {
            if let Poll(streams, ..) = e {
                assert!(t.closure && x.cursor.ready());
                assert_eq!(streams, [PipeStream::Stderr]);
                w.running();
                if let Some(d) = due {
                    d.trip(token, deadline);
                } else {
                    w.exit();
                }
            }
            if let Retire(_, Some(_)) = e
                && due.is_some()
            {
                w.running();
            }
            Pass
        });
        broken(&mut c, deadline);
        assert_eq!(c.trace().polls.len(), 1);
        if let Some(d) = due {
            d.check(wait(&c));
            c.killed();
        } else {
            exit(wait(&c));
            c.exited();
        }
        let ready = c.trace();
        assert!(c.x.cursor.ready() && c.x.inbound_error().is_none());
        assert_eq!(c.receive().unwrap(), FIRST);
        assert_eq!(c.trace(), ready);
        assert_eq!(ready.stdout(), wire(FIRST).len());
        readable(&c.x);
        assert_eq!(c.receive().unwrap(), NEXT);
        assert_eq!(c.trace().stdout(), pair().len());
        finish(&mut c);
        c.refused();
        let exhausted = c.trace();
        assert!(c.x.output.is_none() && c.x.inbound_error().is_none());
        assert_eq!(exhausted.native, ready.native);
        assert_eq!(exhausted.diagnostics, ready.diagnostics);
        assert_eq!(exhausted.polls, ready.polls);
        assert!(c.x.diagnostics().is_empty() && c.x.diagnostic_error().is_none());
    }
}

#[test]
fn neutral_closure_empty_wait_rechecks_live_controls() {
    let mut c = Case::new(Config::cleanup_live());
    c.w.close(1);
    c.w.close(2);
    c.on(|x, w, token, t, e| {
        match e {
            Poll(streams, _, 10, _) => {
                assert!(streams.is_empty() && x.output.is_none() && x.stderr.is_none());
                w.running();
            },
            Polled(_, _, Ok(0)) if t.polls.len() == 2 => token.clone().interrupt(),
            Retire(ExchangeError::Interrupted, Some(_)) => w.running(),
            _ => {},
        }
        Pass
    });
    assert!(matches!(
        c.x.receive(future(), &c.token),
        Err(ExchangeError::Interrupted)
    ));
    c.killed();
    Due::Token.check(wait(&c));
    let t = c.trace();
    assert_eq!(t.polls.len(), 2);
    assert!(t
        .polls
        .iter()
        .all(|(streams, ms, r, _)| streams.is_empty() && *ms == 10 && *r == Ok(0)));
    assert!(t.order.ends_with(&[
        "poll", "polled", "status", "running", "poll", "polled", "status", "running", "retire"
    ]));
    assert_eq!(t.results, [Ok(0)]);
    assert_eq!(t.diagnostics.len(), 1);
    assert_eq!(t.diagnostics[0].2, Ok(0));
}

fn gated_case(config: Config) -> Case {
    let c = Case::new(Config {
        gated_group: true,
        ..config
    });
    c.w.close(0);
    assert_private_running(c.w.pid);
    c
}

fn assert_broken_input(x: &FrameExchange, w: &Worker, t: &Trace) {
    assert!(x.input.is_none() && x.output.is_some() && x.stderr.is_some());
    assert!(x.terminal().is_none() && !t.retired && t.closure);
    assert_eq!(t.injected, 0);
    assert_eq!(t.writes, [(0, HEADER_LEN)]);
    assert_eq!(t.written, [Err(libc::EPIPE)]);
    assert_eq!(t.accepted(), 0);
    assert!(t.order.ends_with(&["write", "written", "closure"]));
    assert!(t.reads.is_empty() && t.polls.is_empty());
    assert_eq!(
        t.native,
        [Operation::Observe(WaitStage::Status, w.pid, false)]
    );
    w.guard.context.assert_waits(
        &[NativeWait::Observe(WaitStage::Status, w.pid, Ok(None))],
        false,
    );
    assert_private_running(w.pid);
}

#[test]
fn neutral_epipe_opt_in_owner_unwind_rescues_child() {
    use std::panic::{catch_unwind, panic_any, AssertUnwindSafe};

    struct UnwindAtClosure;
    let mut c = gated_case(Config {
        steps: vec![],
        ..Config::cleanup_live()
    });
    let worker = c.w.clone();
    let weak = Rc::downgrade(&worker);
    let at_gate = weak.clone();
    c.on(move |x, w, _, t, event| {
        if let Closure = event {
            assert_broken_input(x, w, t);
            // Outer witness, Case and its installed callback.
            assert_eq!(at_gate.strong_count(), 3);
            panic_any(UnwindAtClosure);
        }
        Pass
    });
    let panic = catch_unwind(AssertUnwindSafe(move || {
        let mut owned = c;
        let _ = owned.send(NEXT);
    }))
    .unwrap_err();
    assert!(panic.is::<UnwindAtClosure>());
    assert_eq!(Rc::strong_count(&worker), 1);

    // FrameExchange and its supervisor have unwound. Both control
    // writers still belong to the last Worker and its Fixture.
    let pid = worker.pid;
    let context = worker.guard.context.clone();
    assert_eq!(
        context.take_trace(),
        [
            Operation::Observe(WaitStage::RetirementEntry, pid, false),
            Operation::Signal(SignalStep::InitialGroup, -pid, libc::SIGKILL),
            Operation::Signal(SignalStep::Direct, pid, libc::SIGKILL),
            Operation::Observe(WaitStage::Confirmation, pid, false),
        ]
    );
    context.assert_waits(
        &[
            NativeWait::Observe(WaitStage::Status, pid, Ok(None)),
            NativeWait::Observe(WaitStage::RetirementEntry, pid, Ok(None)),
            NativeWait::Observe(WaitStage::Confirmation, pid, Ok(None)),
        ],
        false,
    );
    worker.guard.check_guard(|guard| {
        assert_eq!(guard.refusal, Some(GuardRefusal::Step));
        assert!(guard.forwarded.is_empty());
    });
    assert_private_running(pid);
    drop(worker);
    assert!(weak.upgrade().is_none());
    context.assert_rescued(pid);
    assert!(context.take_trace().is_empty());
}

fn assert_prefix(x: &FrameExchange, committed: usize) {
    let header = committed.min(HEADER_LEN);
    assert_eq!(x.cursor.used, header);
    assert_eq!(x.cursor.header[..header], wire(FIRST)[..header]);
    assert_eq!(
        x.cursor.length,
        (header == HEADER_LEN).then_some(FIRST.len())
    );
    assert_eq!(x.cursor.body, FIRST[..committed - header]);
    assert!(!x.cursor.ready() && x.inbound_error().is_none());
}

fn assert_closure_waits(c: &Case, interrupted: bool) {
    let pid = c.w.pid;
    let log = c.trace();
    assert_eq!((log.injected, log.retries), (0, 0));
    let mut waits: Vec<_> = (0..log.running)
        .map(|_| NativeWait::Observe(WaitStage::Status, pid, Ok(None)))
        .collect();
    let exit = if interrupted {
        NativeExit::Signaled(libc::SIGKILL)
    } else {
        NativeExit::Exited(EXIT)
    };
    if interrupted {
        assert_eq!(log.running, log.status);
        waits.push(NativeWait::Observe(
            WaitStage::RetirementEntry,
            pid,
            Ok(None),
        ));
        waits.push(NativeWait::Observe(
            WaitStage::Confirmation,
            pid,
            Ok(Some(exit)),
        ));
    } else {
        assert_eq!(log.running + 1, log.status);
        for stage in [WaitStage::Status, WaitStage::RetirementEntry] {
            waits.push(NativeWait::Observe(stage, pid, Ok(Some(exit))));
        }
    }
    let RetirementOutcome::Reaped(status) = c.terminal().retirement.outcome else {
        panic!("missing production reap")
    };
    waits.push(NativeWait::Reap(pid, Ok(status)));
    c.w.guard.context.assert_waits(&waits, true);
    assert_consumed(pid);
    // Also compare ordered operations, selectors, actual signal errno,
    // observation phase and the consuming status against the expected exit.
    c.reaped(exit);
}

#[test]
fn neutral_epipe_empty_boundary_exit() {
    empty_send(0, false);
}

#[test]
fn neutral_epipe_empty_header_exit() {
    empty_send(2, false);
}

#[test]
fn neutral_epipe_empty_body_exit() {
    empty_send(HEADER_LEN + 2, false);
}

#[test]
fn neutral_epipe_empty_interrupt() {
    empty_send(HEADER_LEN + 2, true);
}

fn assert_closure_checkpoint(x: &FrameExchange, t: &Trace, deadline: Instant, tripped: bool) {
    // Sample the lazy status fallback, distinct from wait's entry check.
    let control = x.hook.control.take();
    if t.closure && matches!(t.order.as_slice(), [.., "running", _]) {
        let (checked, due) = control.unwrap();
        assert_eq!(checked, deadline);
        if tripped {
            Due::Token.check(&due.unwrap());
        } else {
            assert!(due.is_none());
        }
    } else {
        assert!(control.is_none());
    }
    if x.stderr.is_none() {
        // From the live stderr EOF on, even an interrupted poll must
        // pass through exactly one checkpoint before another admission.
        assert!(x.input.is_none() && x.output.is_none());
        assert!(
            matches!(
                t.order.as_slice(),
                [.., "diagnostic", "diagnosed"]
                    | [.., "diagnosed" | "polled", "status"]
                    | [.., "status", "running" | "observed"]
                    | [.., "running", "poll"]
                    | [.., "poll", "polled"]
                    | [.., "running" | "observed", "retire"]
            ),
            "{:?}",
            t.order
        );
    }
}

// The worker stays parked through both live EOFs and two real empty
// timeouts. The second timeout is the only gate that can end the wait.
fn empty_send(prefix: usize, interrupt: bool) {
    const LATE: &[u8] = b"late diagnostics";
    let mut c = gated_case(if interrupt {
        Config::cleanup_live()
    } else {
        natural()
    });
    let deadline = future();
    let retired = Rc::new(std::cell::RefCell::new(None));
    let capture = retired.clone();
    let mut inbound = None;
    let mut sent_late = false;
    let mut ticks = 0;
    let mut tripped = None;
    c.on(move |x, w, token, t, event| {
        assert!(x.terminal().is_none() && x.diagnostic_error().is_none());
        assert_eq!(t.injected, 0);
        assert!(deadline.saturating_duration_since(Instant::now()) > Duration::from_secs(5));
        if t.closure {
            assert!(x.input.is_none());
        }
        if ticks < 2 || interrupt {
            assert_private_running(w.pid);
        }
        assert_closure_checkpoint(x, t, deadline, tripped.is_some());
        if t.results.last() == Some(&Ok(0)) && !matches!(event, ReadResult(_)) {
            assert!(x.output.is_none());
            if prefix == 0 {
                assert!(x.inbound_error().is_none());
            } else {
                let error = x.inbound_error().unwrap();
                truncated(error, prefix < HEADER_LEN);
                same(inbound.get_or_insert_with(|| error.clone()), error);
            }
        }
        match event {
            Write(0, bytes) => {
                assert!(x.input.is_some() && !t.closure);
                assert_eq!(bytes, &wire(NEXT)[..HEADER_LEN]);
            },
            Written(0, Err(libc::EPIPE)) => assert!(x.input.is_some()),
            Closure => {
                assert_broken_input(x, w, t);
                if prefix > 0 {
                    w.out(&wire(FIRST)[..prefix]);
                }
                w.close(1);
            },
            Read(_) => {
                assert!(t.closure && !sent_late);
                assert_prefix(x, t.stdout());
            },
            Committed(_) => {
                assert!(t.stdout() <= prefix);
                assert_prefix(x, t.stdout());
            },
            ReadResult(Ok(0)) => {
                assert_eq!(t.stdout(), prefix);
                assert_prefix(x, prefix);
            },
            ReadResult(Ok(_) | Err(libc::EINTR)) | Decode | Reserve(_) => {},
            Diagnostic(false, _) => {},
            DiagnosticResult(false, Err(errno))
                if errno == libc::EAGAIN || errno == libc::EINTR => {},
            DiagnosticResult(false, Ok(n)) => {
                assert!(sent_late && x.output.is_none());
                assert_eq!(x.diagnostics(), &LATE[..t.stderr()]);
                if n == 0 {
                    assert!(x.stderr.is_none());
                    assert_eq!(x.diagnostics(), LATE);
                } else if x.diagnostics() == LATE {
                    assert!(x.stderr.is_some());
                    w.close(2);
                }
            },
            Status => {},
            Observed(Ok(status)) => {
                if ticks == 2 && !interrupt {
                    assert!(matches!(
                        status,
                        ProcessStatus::Exited(ExitObservation {
                            exit: NativeExit::Exited(EXIT),
                            phase: ObservationPhase::BeforeSignalAttempt,
                        })
                    ));
                } else {
                    assert!(matches!(status, ProcessStatus::Running));
                }
            },
            Poll(streams, fds, ms, original) => {
                assert_eq!((ms, original), (10, deadline));
                assert!(t.order.ends_with(&["status", "running", "poll"]));
                assert!(ticks < 2 && x.output.is_none());
                assert_eq!(t.results.last(), Some(&Ok(0)));
                if x.stderr.is_some() {
                    assert_eq!(streams, [PipeStream::Stderr]);
                    assert_eq!(fds.len(), 1);
                    if !sent_late {
                        assert!(x.diagnostics().is_empty());
                        w.err(LATE);
                        sent_late = true;
                    }
                } else {
                    assert!(streams.is_empty() && fds.is_empty());
                    assert_eq!(t.diagnostics.last().unwrap().2, Ok(0));
                    assert_eq!(x.diagnostics(), LATE);
                }
            },
            Polled([PipeStream::Stderr], [fd], result) => {
                assert!(t.order.ends_with(&["poll", "polled"]));
                let pipe = x.stderr.as_ref().unwrap();
                assert_eq!((fd.fd, fd.events), (pipe.as_raw_fd(), libc::POLLIN));
                if result != Err(libc::EINTR) {
                    assert_eq!(result, Ok(1));
                    assert_ne!(fd.revents & libc::POLLIN, 0);
                }
            },
            Polled([], [], Err(libc::EINTR)) => {},
            Polled([], [], Ok(0)) => {
                ticks += 1;
                if ticks == 2 {
                    assert_private_running(w.pid);
                    if interrupt {
                        tripped = Some(Instant::now());
                        token.clone().interrupt();
                    } else {
                        w.request("exit");
                        assert_reserved_exit(w.pid, EXIT);
                    }
                }
            },
            Retire(primary, Some(decision)) => {
                assert_eq!(ticks, 2);
                assert_eq!(
                    t.native,
                    vec![Operation::Observe(WaitStage::Status, w.pid, false); t.status]
                );
                assert!(x.output.is_none() && x.stderr.is_none());
                epipe(primary);
                if interrupt {
                    assert!(tripped.unwrap().elapsed() < Duration::from_secs(5));
                    assert!(t
                        .order
                        .ends_with(&["polled", "status", "running", "retire"]));
                    Due::Token.check(decision);
                } else {
                    assert!(t
                        .order
                        .ends_with(&["polled", "status", "observed", "retire"]));
                    exit(decision);
                }
                capture.replace(Some((primary.clone(), inbound.clone())));
            },
            other => panic!("unexpected closure event {other:?}"),
        }
        Pass
    });

    broken(&mut c, deadline);
    let (primary, inbound) = retired.take().unwrap();
    same(&primary, &c.terminal().primary);
    match &inbound {
        Some(sticky) => same(sticky, c.x.inbound_error().unwrap()),
        None => assert!(c.x.inbound_error().is_none()),
    }
    if interrupt {
        Due::Token.check(wait(&c));
    } else {
        exit(wait(&c));
    }
    assert_closure_waits(&c, interrupt);
    for _ in 0..2 {
        c.refused();
        let error = c.stored();
        same(&primary, &c.terminal().primary);
        if prefix == 0 {
            assert!(c.x.inbound_error().is_none());
            same(&primary, &error);
        } else {
            let sticky = inbound.as_ref().unwrap();
            assert!(!std::ptr::eq(frame(sticky), frame(&primary)));
            same(sticky, c.x.inbound_error().unwrap());
            same(sticky, &error);
        }
        assert_eq!(c.x.diagnostics(), LATE);
        assert!(c.x.diagnostic_error().is_none());
    }
}

#[test]
fn neutral_epipe_staging_rejection_preserves_write_cause() {
    let mut c = Case::cap(Config::cleanup_live(), 8);
    c.w.close(0);
    c.w.out(&pair());
    broken(&mut c, future());
    c.killed();
    let t = c.trace();
    assert_eq!(t.results, [Ok(4)]);
    assert!(t.reserves.is_empty() && t.polls.is_empty());
    let err = c.stored();
    assert!(matches!(
        frame(&err),
        FrameError::PayloadTooLarge { max_payload_len: 8 }
    ));
    same(wait(&c), &err);
    epipe(&c.terminal().primary);
}

#[test]
fn neutral_epipe_staging_stdout_eof_waits_for_natural_exit() {
    for prefix in [0, 2, 6] {
        let mut c = Case::new(natural());
        c.w.close(0);
        if prefix > 0 {
            c.w.out(&pair()[..prefix]);
        }
        c.w.close(1);
        c.on(|x, w, _, t, e| {
            if let Poll(streams, ..) = e {
                assert!(x.output.is_none() && x.stderr.is_some());
                assert_eq!(t.results.last(), Some(&Ok(0)));
                assert_eq!(streams, [PipeStream::Stderr]);
                w.running();
                w.err(b"late");
                w.exit();
            }
            Pass
        });
        broken(&mut c, future());
        c.exited();
        exit(wait(&c));
        assert_eq!(c.trace().polls.len(), 1);
        assert_eq!(c.x.diagnostics(), b"late");
        if prefix > 0 {
            truncated(&c.stored(), prefix == 2);
        } else {
            epipe(&c.stored());
        }
    }
}

#[test]
fn backpressured_poll_close_reaches_native_epipe() {
    let mut c = Case::cap(natural(), BULK);
    let deadline = future();
    let mut short = false;
    c.on(move |x, w, token, t, e| {
        assert!(!token.is_interrupted() && Instant::now() < deadline);
        match e {
            Write(offset, bytes) if t.polls.is_empty() && offset > 0 => {
                if short {
                    return Limit(1);
                }
                assert!(bytes.len() > CHUNK);
            },
            Written(offset, Ok(n)) if offset > 0 && n < t.writes.last().unwrap().1 => short = true,
            Poll(streams, _, _, d) if !t.closure => {
                assert_eq!(d, deadline);
                assert_eq!(streams[0], PipeStream::Stdin);
                assert!(short && t.accepted() > 4);
                w.running();
                assert_eq!(t.written.last(), Some(&Err(libc::EAGAIN)));
                if t.polls.len() == 2 {
                    assert_eq!(t.polls[0].2, Ok(0));
                    w.close(0);
                }
            },
            Polled(_, fds, Ok(1)) if !t.closure => {
                assert_ne!(fds[0].revents & (libc::POLLERR | libc::POLLHUP), 0);
                assert_eq!(fds[0].revents & libc::POLLNVAL, 0);
                w.running();
            },
            Write(offset, _) if t.polls.len() == 2 => {
                assert_eq!(offset, t.accepted());
                w.running();
            },
            Closure => {
                // Only the positive writer wake can precede this EPIPE.
                assert_eq!(t.polls.len(), 2);
                assert_eq!(t.written.last(), Some(&Err(libc::EPIPE)));
                assert!(t.order.ends_with(&[
                    "polled",
                    "status",
                    "running",
                    "diagnostic",
                    "diagnosed",
                    "write",
                    "written",
                    "closure",
                ]));
                w.running();
                w.out(&wire(NEXT));
                w.err(LIVE);
            },
            Observed(Ok(ProcessStatus::Running)) if t.closure && x.cursor.ready() => {
                assert_eq!(x.diagnostics(), LIVE);
                w.exit();
            },
            _ => {},
        }
        Pass
    });
    let e = c.x.send(&vec![b'x'; BULK], deadline, &c.token).unwrap_err();
    epipe(&e);
    c.exited();
    exit(wait(&c));
    let t = c.trace();
    assert_eq!(t.polls.len(), 3);
    assert_eq!(t.polls[1].2, Ok(1));
    assert!(t.polls[1].3[0] & (libc::POLLERR | libc::POLLHUP) != 0);
    assert_eq!(t.written.last(), Some(&Err(libc::EPIPE)));
    assert_eq!(t.written[t.written.len() - 2], Err(libc::EAGAIN));
    assert_eq!(t.writes.last().unwrap().0, t.accepted());
    assert_eq!(c.receive().unwrap(), NEXT);
    finish(&mut c);
}

fn status_failure(send: bool) {
    let mut c = Case::new(natural());
    c.w.close(if send { 0 } else { 1 });
    c.on(move |x, w, _, t, e| {
        match e {
            Closure => {
                assert!(t.running > 0 && x.input.is_none());
                w.running();
                w.err(LIVE);
                w.guard.fail_observe(WaitStage::Status, libc::EIO);
            },
            Observed(Err(err)) => assert_eq!(err.raw_os_error(), Some(libc::EIO)),
            Retire(_, Some(ExchangeError::Status(_))) => {
                w.guard.fault_spent();
                w.running();
                if send {
                    w.out(&pair());
                }
                w.exit();
            },
            _ => {},
        }
        Pass
    });
    if send {
        broken(&mut c, future());
    } else {
        let e = c.receive().unwrap_err();
        same(wait(&c), &e);
    }
    c.exited();
    let t = c.trace();
    assert_eq!(t.status, t.running + 1);
    assert!(t.polls.is_empty());
    assert_eq!(t.stdout(), 0);
    assert!(
        matches!(wait(&c),ExchangeError::Status(f) if f.stage==WaitStage::Status && f.error.raw_os_error()==Some(libc::EIO))
    );
    assert_eq!(c.x.diagnostics(), LIVE);
    if send {
        ordered(&mut c);
    } else {
        same(&c.stored(), wait(&c));
    }
}
#[test]
fn clean_eof_status_error_survives_owned_reap() {
    status_failure(false)
}
#[test]
fn epipe_status_error_survives_owned_reap() {
    status_failure(true)
}

fn partial(prefix: usize, send_due: Due, recv_due: Option<Due>) {
    let mut c = Case::new(natural());
    c.w.close(0);
    c.w.out(&pair()[..prefix]);
    let deadline = send_due.deadline();
    c.on(move |x, w, token, t, e| {
        match e {
            Closure => w.err(LIVE),
            Observed(Ok(ProcessStatus::Running)) if t.closure && t.stdout() == prefix => {
                w.running();
                assert!(!x.cursor.ready());
                send_due.trip(token, deadline);
            },
            Retire(primary, Some(decision)) => {
                w.running();
                epipe(primary);
                send_due.check(decision);
                w.out(&pair()[prefix..]);
                w.exit();
                readable(x);
            },
            _ => {},
        }
        Pass
    });
    broken(&mut c, deadline);
    c.exited();
    send_due.check(wait(&c));
    assert_eq!(c.x.diagnostics(), LIVE);
    let before = c.trace();
    assert_eq!(before.stdout(), prefix);
    assert_eq!(c.x.cursor.used, prefix.min(4));
    assert_eq!(c.x.cursor.body, &FIRST[..prefix.saturating_sub(4)]);
    let facts = format!("{:?}", c.terminal());
    if let Some(due) = recv_due {
        let deadline = due.deadline();
        c.token = Interrupt::default();
        c.on(move |x, _, token, t, e| match e {
            Read(7) => {
                assert_eq!(x.cursor.body, b"ab");
                assert!(!token.is_interrupted() && Instant::now() < deadline);
                Limit(2)
            },
            Committed(2) => {
                assert_eq!(x.cursor.header, 9u32.to_be_bytes());
                assert_eq!(x.cursor.length, Some(9));
                assert_eq!(x.cursor.body, b"abcd");
                assert_eq!(t.stdout(), 8);
                readable(x);
                due.trip(token, deadline);
                Pass
            },
            ReadResult(Ok(2)) => Pass,
            _ => panic!("unexpected post-reap admission {e:?}"),
        });
        let error = c.x.receive(deadline, &c.token).unwrap_err();
        due.check(&error);
        assert_eq!(c.x.cursor.body, b"abcd");
        readable(&c.x);
        let t = c.trace();
        assert_eq!(t.reads.len(), before.reads.len() + 1);
        assert_eq!(t.results.last(), Some(&Ok(2)));
        assert_eq!(t.injected, 1);
        assert_eq!(format!("{:?}", c.terminal()), facts);
    }
    c.on(|_, _, _, _, _| Pass);
    let index = c.trace().reads.len();
    ordered(&mut c);
    let after = c.trace();
    assert_eq!(
        after.reads[index].1,
        if recv_due.is_some() {
            4
        } else {
            prefix.saturating_sub(4)
        }
    );
    assert_eq!(after.native, before.native);
    assert_eq!(after.polls, before.polls);
    assert_eq!(after.diagnostics, before.diagnostics);
    assert_eq!(after.retries, 0);
    assert_eq!(after.decodes, 2);
    assert_eq!(after.reserves, [9, 4]);
    assert_eq!(after.results.last(), Some(&Ok(0)));
    assert_eq!(format!("{:?}", c.terminal()), facts);
}
#[test]
fn neutral_epipe_partial_frame_survives_control() {
    for prefix in [2, 6] {
        for control in [Due::Time, Due::Token] {
            partial(prefix, control, None);
        }
    }
    partial(6, Due::Time, Some(Due::Token));
    partial(6, Due::Token, Some(Due::Time));
}

fn pending_case(partial: bool) {
    let mut c = Case::new(natural());
    c.w.close(0);
    let n = if partial { 6 } else { 13 };
    c.w.out(&pair()[..n]);
    c.w.guard
        .fail_observe(WaitStage::RetirementEntry, libc::EIO);
    c.on(move |_, w, token, t, e| {
        if matches!(e, Observed(Ok(ProcessStatus::Running))) && t.closure && t.stdout() == n {
            w.running();
            token.interrupt();
        }
        Pass
    });
    broken(&mut c, future());
    pending(&c.terminal().retirement, WaitStage::RetirementEntry);
    assert!(c.terminal().retirement.observation.is_none());
    assert!(matches!(wait(&c), ExchangeError::Interrupted));
    assert!(c.x.diagnostics().is_empty());
    c.w.running();
    let log = c.trace();
    assert!(log
        .native
        .iter()
        .all(|op| matches!(op, Operation::Observe(..))));
    if partial {
        epipe(&c.receive().unwrap_err());
        assert_eq!(c.trace().results.last(), Some(&Err(libc::EAGAIN)));
        assert_eq!(c.trace().native, log.native);
        assert_eq!(c.trace().polls, log.polls);
        assert_eq!(c.x.cursor.body, b"ab");
    }
    c.refused();
    assert!(c.x.output.is_some());
    c.w.out(&pair()[n..]);
    if partial {
        assert_eq!(c.receive().unwrap(), FIRST);
        assert_eq!(c.receive().unwrap(), NEXT);
        assert_eq!(c.trace().native, log.native);
    }
    c.w.err(b"late");
    c.w.exit();
    c.x.retry_cleanup().unwrap();
    c.exited();
    assert_eq!(c.x.diagnostics(), b"late");
    epipe(&c.terminal().primary);
    assert!(matches!(wait(&c), ExchangeError::Interrupted));
    if partial {
        finish(&mut c);
    } else {
        ordered(&mut c);
    }
}
#[test]
fn cleanup_pending_before_observation_retries_owner() {
    pending_case(false)
}
#[test]
fn cleanup_pending_quiet_preserves_partial_receive() {
    pending_case(true)
}

#[test]
fn cleanup_pending_after_final_signal_retries_reap_only() {
    for due in [false, true] {
        let mut c = Case::new(Config {
            fail_reap_once: true,
            ..Config::cleanup_live()
        });
        c.w.close(0);
        c.w.close(2);
        c.w.out(&wire(FIRST));
        c.on(|x, _, token, _, e| {
            if matches!(e, Observed(Ok(ProcessStatus::Running))) && x.cursor.ready() {
                token.interrupt();
            }
            Pass
        });
        broken(&mut c, future());
        let killed = NativeExit::Signaled(libc::SIGKILL);
        pending(&c.terminal().retirement, WaitStage::Reap);
        assert_eq!(c.terminal().retirement.observation.unwrap().exit, killed);
        assert!(c.x.stderr.is_none() && c.x.cursor.ready());
        c.w.witness(killed);
        c.refused();
        c.w.witness(killed);
        let before = c.trace();
        let token = Interrupt::default();
        if due {
            token.interrupt();
        }
        assert_eq!(
            c.x.receive(if due { Instant::now() } else { future() }, &token)
                .unwrap(),
            FIRST
        );
        assert_eq!(c.trace(), before);
        c.w.witness(killed);
        assert!(matches!(wait(&c), ExchangeError::Interrupted));
        c.x.retry_cleanup().unwrap();
        c.killed();
        let after = c.trace();
        assert_eq!(
            &after.native[before.native.len()..],
            [Operation::Reap(c.w.pid)]
        );
        c.x.retry_cleanup().unwrap();
        assert_eq!(c.trace(), after);
        finish(&mut c);
    }
}

fn lost(held: bool) {
    let mut c = Case::new(natural());
    let _writer = held.then(|| c.w.hold(1));
    c.w.close(0);
    c.w.out(&pair());
    c.on(|_, w, _, _, e| {
        if matches!(e, Closure) {
            w.guard.fail_observe(WaitStage::Status, libc::ECHILD);
        }
        Pass
    });
    broken(&mut c, future());
    assert!(
        matches!(&c.terminal().retirement.outcome,RetirementOutcome::Lost(f) if f.stage==WaitStage::Status && f.error.raw_os_error()==Some(libc::ECHILD))
    );
    assert!(matches!(wait(&c), ExchangeError::Lost(_)));
    assert!(c.terminal().retirement.observation.is_none());
    c.w.running();
    c.refused();
    let log = c.trace();
    assert!(log
        .native
        .iter()
        .all(|op| matches!(op, Operation::Observe(WaitStage::Status, ..))));
    if !held {
        c.w.close(1);
    }
    ordered(&mut c);
    assert_eq!(
        c.trace().results.last().copied(),
        Some(if held { Err(libc::EAGAIN) } else { Ok(0) })
    );
    assert!(c.x.output.is_none());
    epipe(&c.stored());
    for _ in 0..2 {
        c.x.retry_cleanup().unwrap();
    }
    assert_eq!(c.trace().native, log.native);
    drop(c.x);
    c.w.running();
    assert!(c.w.guard.context.take_trace().is_empty());
    c.w.exit();
    assert_eq!(
        c.w.guard.fallback_reap().unwrap().unwrap().code(),
        Some(EXIT)
    );
    assert_reaped(c.w.pid);
}
#[test]
fn cleanup_lost_at_status_keeps_cause_and_output() {
    lost(false)
}
#[test]
fn clean_lost_quiet_stdout_stays_exhausted() {
    lost(true)
}

// Cross the same real EOF/EPIPE boundary with an already observable exit,
// or release the exit only once a control has been selected while Running.
fn collision(send: bool, prefix: usize, fault: bool, control: Option<Due>, early: bool) {
    let mut c = Case::new(if control.is_none() {
        Config::cleanup_live()
    } else {
        natural()
    });
    if send {
        c.w.close(0);
    }
    if prefix > 0 {
        c.w.out(&pair()[..prefix]);
    }
    if !send || prefix > 0 {
        c.w.close(1);
    }
    let deadline = control.map_or_else(future, Due::deadline);
    let mut armed = false;
    let mut injected = false;
    let mut tripped = false;
    c.on(move |x, w, token, t, e| {
        if !t.closure {
            return Pass;
        }
        if injected && matches!(e, Diagnostic(..) | Poll(..) | Read(..)) && !t.retired {
            panic!("continued after closure diagnostic fault");
        }
        if !armed && (!send || prefix == 0 || x.output.is_none()) {
            armed = true;
            assert!(x.input.is_none());
            w.running();
            w.err(LIVE);
            if send && prefix == 0 {
                w.out(&pair());
            }
        }
        match e {
            Diagnostic(false, _) if armed && fault && x.diagnostics() == LIVE => {
                assert!(!injected);
                injected = true;
                return Error(libc::EIO);
            },
            Status if armed && !tripped => {
                assert_eq!(x.diagnostics(), LIVE);
                assert_eq!(x.stderr.is_none(), fault);
                w.running();
                if let Some(d) = control {
                    d.trip(token, deadline);
                    tripped = true;
                    if early {
                        w.exit();
                    }
                }
            },
            Retire(_, Some(decision)) => {
                if early {
                    exit(decision);
                } else if let Some(d) = control {
                    d.check(decision);
                    w.running();
                    w.exit();
                } else {
                    w.running();
                    assert!(matches!(decision, ExchangeError::Diagnostics(_)));
                }
            },
            _ => {},
        }
        Pass
    });
    let error = if send {
        c.x.send(NEXT, deadline, &c.token).unwrap_err()
    } else {
        c.x.receive(deadline, &c.token).unwrap_err()
    };
    if control.is_some() {
        c.exited();
    } else {
        c.killed();
    }
    let t = c.trace();
    assert!(t.polls.is_empty());
    assert_eq!(t.injected, usize::from(fault));
    assert_eq!(c.x.diagnostics(), LIVE);
    if fault {
        assert_eq!(
            c.x.diagnostic_error().unwrap().raw_os_error(),
            Some(libc::EIO)
        );
        assert_eq!(t.diagnostics.last().unwrap().2, Err(libc::EIO));
    }
    same(&error, &c.terminal().primary);
    if early {
        exit(wait(&c));
    } else if let Some(d) = control {
        d.check(wait(&c));
    } else {
        assert!(std::ptr::addr_eq(
            wait(&c).source().unwrap(),
            c.x.diagnostic_error().unwrap()
        ));
    }
    if send {
        epipe(&error);
    } else if prefix == 0 {
        same(wait(&c), &error);
    } else {
        truncated(&error, prefix == 2);
    }
    if prefix > 0 {
        truncated(&c.stored(), prefix == 2);
    } else if send {
        ordered(&mut c);
    } else {
        same(&error, &c.stored());
    }
    assert_eq!(c.trace().diagnostics, t.diagnostics);
}

fn closure_order(send: bool) {
    for due in CONTROLS {
        for early in [false, true] {
            collision(send, 0, false, Some(due), early);
        }
    }
}
#[test]
fn neutral_eof_wait_observable_exit_wins_controls() {
    closure_order(false)
}
#[test]
fn neutral_epipe_wait_observable_exit_wins_controls() {
    closure_order(true)
}
#[test]
fn neutral_closure_stderr_fault_retires_preserving_causes() {
    for send in [false, true] {
        for prefix in [0, 2, 6] {
            collision(send, prefix, true, None, false);
            if send || prefix > 0 {
                for early in [false, true] {
                    collision(send, prefix, true, Some(Due::Token), early);
                }
            }
        }
    }
}
#[test]
fn neutral_clean_eof_fault_returns_observable_exit() {
    collision(false, 0, true, Some(Due::Token), true)
}
#[test]
fn neutral_clean_eof_fault_returns_latched_control() {
    for due in [Due::Token, Due::Time] {
        collision(false, 0, true, Some(due), false);
    }
}

fn ordinary_live_stderr_eio() {
    let mut c = Case::new(Config::cleanup_live());
    c.w.out(&pair()[..6]);
    let deadline = future();
    let saved = Rc::new(Cell::new(None));
    let source = saved.clone();
    let mut faulted = false;
    c.on(move |x, w, token, t, e| {
        assert!(!token.is_interrupted() && Instant::now() < deadline);
        if faulted && !matches!(e, DiagnosticResult(false, Err(libc::EIO)) | Retire(..)) {
            panic!("another admission after stderr EIO: {e:?}");
        }
        match e {
            Committed(2) => {
                assert_eq!(x.cursor.body, b"ab");
                w.err(LIVE);
            },
            Diagnostic(false, _) if x.diagnostics() == LIVE => {
                assert_eq!(t.stdout(), 6);
                assert_eq!(t.stderr(), 12);
                assert_eq!(x.cursor.body, b"ab");
                assert_eq!(mask(x.output.as_ref().unwrap()), 0);
                assert_eq!(mask(x.stderr.as_ref().unwrap()), 0);
                w.running();
                assert_eq!(t.running, t.status);
                assert_eq!(t.batch, 2);
                faulted = true;
                return Error(libc::EIO);
            },
            DiagnosticResult(false, Err(libc::EIO)) => {
                source.set(x.diagnostic_error().map(std::ptr::from_ref))
            },
            Retire(ExchangeError::Diagnostics(_), None) => {
                assert!(faulted && x.stderr.is_none() && x.input.is_none());
                assert_eq!(x.cursor.body, b"ab");
                w.running();
                w.out(&pair()[6..]);
                readable(x);
                w.running();
            },
            _ => {},
        }
        Pass
    });
    let error = c.x.receive(deadline, &c.token).unwrap_err();
    assert!(matches!(error, ExchangeError::Diagnostics(_)));
    assert_eq!(
        saved.get(),
        Some(std::ptr::from_ref(
            error.source().unwrap().downcast_ref::<io::Error>().unwrap()
        ))
    );
    assert_eq!(saved.get(), c.x.diagnostic_error().map(std::ptr::from_ref));
    assert_eq!(
        c.x.diagnostic_error().unwrap().raw_os_error(),
        Some(libc::EIO)
    );
    c.killed();
    assert!(!c.token.is_interrupted() && Instant::now() < deadline);
    let t = c.trace();
    assert_eq!(t.injected, 1);
    assert_eq!(t.stdout(), 6);
    assert_eq!(t.reserves, [9]);
    assert_eq!(t.decodes, 1);
    assert_eq!(c.x.diagnostics(), LIVE);
    assert!(c.x.inbound_error().is_none() && c.terminal().closure.is_none());
    assert!(t.polls.is_empty());
    readable(&c.x);
    assert_eq!(c.x.cursor.body, b"ab");
    c.on(|x, _, _, _, e| {
        assert!(x.stderr.is_none() && x.input.is_none());
        assert!(matches!(
            e,
            Read(_) | ReadResult(_) | Decode | Reserve(_) | Committed(_)
        ));
        Pass
    });
    ordered(&mut c);
    let after = c.trace();
    assert_eq!(after.reads[t.reads.len()], (4, 2, 7));
    assert_eq!(after.reserves, [9, 4]);
    assert_eq!(after.decodes, 2);
    assert_eq!(after.results.last(), Some(&Ok(0)));
    assert_eq!(t.native, after.native);
    assert_eq!(t.diagnostics, after.diagnostics);
    same(&error, &c.stored());
    assert_eq!(c.x.diagnostics(), LIVE);
}

fn pressure_progress() {
    let mut c = Case::new(natural());
    c.send(NEXT).unwrap();
    c.w.check(&wire(NEXT));
    let capacity = c.w.ask(&format!("fill 0 {BULK}"));
    assert!((1..BULK).contains(&capacity));
    let mut accepted = capacity;
    let total = capacity + 2 * LIMIT;
    let mut finishing = false;
    let mut replied = false;
    c.on(move |x, w, _, t, e| {
        match e {
            DiagnosticResult(false, Ok(n)) if !finishing => {
                assert!(n > 0);
                let pos = w.ask(&format!("fill {accepted} {total}"));
                assert!(pos >= accepted && pos < total);
                accepted = pos;
            },
            Status if !finishing && t.stderr() > 0 => {
                assert!(accepted > capacity && accepted > t.stderr());
                assert_eq!(
                    t.diagnostics.iter().filter(|(_, _, r)| r.is_ok()).count(),
                    16
                );
                assert_ne!(mask(x.stderr.as_ref().unwrap()) & libc::POLLIN, 0);
                w.running();
                finishing = true;
                w.request(&format!("finish {accepted} {total}"));
            },
            DiagnosticResult(false, Ok(_)) if finishing && !replied && t.stderr() == total => {
                assert_eq!(w.count(), total);
                w.running();
                w.out(&wire(FIRST));
                replied = true;
            },
            _ => {},
        }
        Pass
    });
    assert_eq!(c.receive().unwrap(), FIRST);
    assert_eq!(c.trace().stderr(), total);
    assert_eq!(c.x.diagnostics(), pattern(LIMIT));
    c.w.running();
    assert!(c.x.terminal().is_none());
    c.w.out(&wire(NEXT));
    assert_eq!(c.receive().unwrap(), NEXT);
    c.w.running();
    cleaned(&mut c);
}

#[test]
fn ordinary_live_receive_progresses_through_stderr_pressure() {
    pressure_progress();
    ordinary_live_stderr_eio();
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Late {
    Short,
    Interrupted,
    Excess,
    Ceiling,
    Quiet,
    Eof,
    Signal,
}
fn late(mode: Late) {
    let signaled = mode == Late::Signal;
    let expected = if signaled {
        NativeExit::Signaled(libc::SIGTERM)
    } else {
        NativeExit::Exited(EXIT)
    };
    let mut c = Case::new(Config::terminal(expected));
    let (start, size) = match mode {
        Late::Short | Late::Interrupted => (61440, 4096),
        Late::Excess => (65408, 256),
        _ => (0, 32),
    };
    let _writer = matches!(mode, Late::Quiet | Late::Short | Late::Excess).then(|| c.w.hold(2));
    let limited = matches!(mode, Late::Short | Late::Interrupted);
    if limited {
        c.x.hook.final_chunk.set(256);
    }
    c.w.close(0);
    let mut accepted = 0;
    let mut count = 0;
    c.on(move |x, w, token, t, e| {
        match e {
            Diagnostic(false, _) if t.closure && accepted < start && accepted == t.stderr() => {
                let size = CHUNK.min(start - accepted);
                assert_eq!(w.ask(&format!("pattern {accepted} {size}")), size);
                accepted += size;
            },
            Observed(Ok(ProcessStatus::Running))
                if t.closure
                    && t.stderr() == start
                    && t.diagnostics.last().unwrap().2 == Err(libc::EAGAIN) =>
            {
                assert_eq!(accepted, start);
                assert_eq!(x.diagnostics(), pattern(start));
                assert_eq!(mask(x.stderr.as_ref().unwrap()), 0);
                token.clone().interrupt();
            },
            Retire(_, Some(ExchangeError::Interrupted)) => {
                w.running();
                assert_eq!(w.ask(&format!("pattern {start} {size}")), size);
                assert_ne!(mask(x.stderr.as_ref().unwrap()) & libc::POLLIN, 0);
                if signaled {
                    w.request("signal");
                    w.witness(expected);
                } else {
                    w.exit();
                }
            },
            Diagnostic(true, offer) => {
                assert_reaped(w.pid);
                assert_eq!(x.diagnostics().len(), t.stderr());
                count += 1;
                if limited {
                    assert_eq!(offer, 256.min(LIMIT - t.stderr()));
                    assert_ne!(mask(x.stderr.as_ref().unwrap()) & libc::POLLIN, 0);
                    if count == 1 {
                        return if mode == Late::Short {
                            Limit(128)
                        } else {
                            Error(libc::EINTR)
                        };
                    }
                }
                if mode == Late::Ceiling {
                    assert!(count <= 16);
                    return Error(libc::EINTR);
                }
            },
            DiagnosticResult(true, r) if limited => {
                if count == 1 {
                    assert_eq!(
                        r,
                        if mode == Late::Short {
                            Ok(128)
                        } else {
                            Err(libc::EINTR)
                        }
                    );
                    assert_eq!(x.diagnostics(), pattern(t.stderr()));
                }
                if count == 16 {
                    assert!(t.stderr() <= LIMIT - 128);
                    assert_ne!(mask(x.stderr.as_ref().unwrap()) & libc::POLLIN, 0);
                }
            },
            _ => {},
        }
        Pass
    });
    broken(&mut c, future());
    c.reaped(expected);
    Due::Token.check(wait(&c));
    let t = c.trace();
    let results: Vec<_> = t.diagnostics.iter().filter(|d| d.0).map(|d| d.2).collect();
    let captured = if mode == Late::Ceiling {
        0
    } else {
        LIMIT.min(start + size)
    };
    assert_eq!(c.x.diagnostics(), pattern(captured));
    assert_eq!(t.stderr(), captured);
    assert!(c.x.stderr.is_none() && c.x.diagnostic_error().is_none());
    match mode {
        Late::Short | Late::Interrupted => {
            assert_eq!(results.len(), 17);
            assert_eq!(results.iter().flatten().sum::<usize>(), 4096);
        },
        Late::Ceiling => assert_eq!(results, [Err(libc::EINTR); 16]),
        Late::Excess => assert_eq!(results, [Ok(128)]),
        Late::Quiet => assert_eq!(results, [Ok(32), Err(libc::EAGAIN)]),
        Late::Eof | Late::Signal => assert_eq!(results, [Ok(32), Ok(0)]),
    }
    c.x.retry_cleanup().unwrap();
    assert_eq!(c.trace(), t);
}

#[test]
fn stderr_batches_eof_and_late_exit_diagnostics() {
    pressure_progress();
    let mut c = Case::new(natural());
    c.w.err(LIVE);
    c.w.close(2);
    c.on(|_, w, _, t, e| {
        if let Poll(streams, ..) = e {
            assert_eq!(streams, [PipeStream::Stdout]);
            assert_eq!(t.diagnostics.last().unwrap().2, Ok(0));
            w.out(&wire(FIRST));
        }
        Pass
    });
    assert_eq!(c.receive().unwrap(), FIRST);
    assert_eq!(c.trace().polls.len(), 1);
    assert_eq!(c.x.diagnostics(), LIVE);
    cleaned(&mut c);
    for mode in [
        Late::Eof,
        Late::Signal,
        Late::Quiet,
        Late::Short,
        Late::Interrupted,
        Late::Excess,
        Late::Ceiling,
    ] {
        late(mode);
    }
}

#[test]
fn final_reply_after_fresh_would_block_survives_retirement() {
    let mut c = Case::new(natural());
    c.on(|_, w, _, t, event| {
        if let ReadResult(Err(libc::EAGAIN)) = event {
            assert_eq!(t.results, [Err(libc::EAGAIN)]);
            w.running();
            w.out(&wire(FIRST));
            w.exit();
        }
        Pass
    });
    assert_eq!(c.receive().unwrap(), FIRST);
    c.exited();
    assert_eq!(c.trace().results.first(), Some(&Err(libc::EAGAIN)));
    finish(&mut c);
}
