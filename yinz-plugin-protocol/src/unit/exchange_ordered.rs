//! Native Ordered ordering tests. Only the explicitly armed boundary changes
//! time, injects a fault, or limits a syscall offer. Watchdogs use real time.
use super::fixture::*;
use super::*;
use crate::supervisor::{
    fixture::{assert_reaped, Config, Operation, EXIT},
    PendingReason,
};
use Action::*;
use Event::*;

const FIRST: &[u8] = b"abcdefghi";
const NEXT: &[u8] = b"next";
const BULK: usize = 4 * 1024 * 1024;
const AGAIN: Outcome = Err(libc::EAGAIN);
const RUNNING: &[&str] = &[
    "batch",
    "diagnostic",
    "diagnosed",
    "time",
    "clear",
    "status",
    "running",
];

fn pair() -> Vec<u8> {
    [wire(FIRST), wire(NEXT)].concat()
}

fn live() -> Case {
    Case::ordered(Config::cleanup_live(), FIRST.len())
}

fn frame(error: &ExchangeError) -> &FrameError {
    let ExchangeError::Frame(error) = error else {
        panic!("{error:?}")
    };
    error
}

fn diagnostic(c: &Case, err: &ExchangeError) {
    let ExchangeError::Diagnostics(source) = err else {
        panic!("{err:?}")
    };
    assert_eq!(source.raw_os_error(), Some(libc::EIO));
    assert!(std::ptr::eq(
        source.as_ref(),
        c.x.diagnostic_error().unwrap()
    ));
    same(&c.terminal().primary, err);
}

fn epipe(c: &Case, err: &ExchangeError) {
    assert!(matches!(frame(err), FrameError::Write(e) if e.raw_os_error() == Some(libc::EPIPE)));
    same(&c.terminal().primary, err);
    assert!(c.x.broken_input() && !c.x.stdout_eof());
    assert!(c.terminal().closure.is_none());
    assert!(c.trace().reads.is_empty());
}

fn through_retire(t: &Trace) -> &[&'static str] {
    &t.order[..=t.order.iter().position(|s| *s == "retire").unwrap()]
}

fn sequence(t: &Trace, expected: &[&str]) {
    assert!(
        t.order.windows(expected.len()).any(|w| w == expected),
        "{:?}",
        t.order
    );
}

// Check each sample against the supplied controls, including poll budgeting.
// Recovery calls use fresh controls and the native clock.
fn checked<T>(
    c: &mut Case,
    deadline: Instant,
    op: impl FnOnce(&mut FrameExchange, &Interrupt) -> T,
) -> T {
    let before = c.trace();
    let result = op(&mut c.x, &c.token);
    let t = c.trace();
    assert!(!t.closure);
    for d in &t.deadlines[before.deadlines.len()..] {
        assert_eq!(*d, deadline);
    }
    for (id, _) in &t.tokens[before.tokens.len()..] {
        assert_eq!(*id, Arc::as_ptr(&c.token.0) as usize);
    }
    if let Some(now) = c.x.hook.clock.take() {
        assert_eq!(now, deadline);
    }
    c.on(|_, _, _, _, _| Pass);
    result
}

fn recv(c: &mut Case, deadline: Instant) -> Result<Vec<u8>, ExchangeError> {
    checked(c, deadline, |x, token| x.receive(deadline, token))
}

fn send_at(c: &mut Case, b: &[u8], deadline: Instant) -> Result<(), ExchangeError> {
    checked(c, deadline, |x, token| x.send(b, deadline, token))
}

fn ordered(c: &mut Case) {
    assert_eq!(c.receive().unwrap(), FIRST);
    assert_eq!(c.trace().stdout(), wire(FIRST).len());
    readable(&c.x);
    assert_eq!(c.receive().unwrap(), NEXT);
    let err = c.receive().unwrap_err();
    same(&c.terminal().primary, &err);
    assert!(c.x.stdout_eof());
    c.stored();
}

fn finish_live(c: &mut Case) {
    c.w.running();
    assert!(c.x.terminal().is_none());
    c.w.exit();
    assert!(matches!(
        c.x.send(b"", future(), &Interrupt::default()),
        Err(ExchangeError::Exited(NativeExit::Exited(EXIT)))
    ));
    c.exited();
}

// Trace::record also verifies the actual Status operation at each observation.
fn first_running(w: &Worker, t: &Trace) {
    assert_eq!(
        t.native,
        [Operation::Observe(WaitStage::Status, w.pid, false)]
    );
    assert_eq!(t.running, 1);
    assert!(t.order.ends_with(RUNNING));
    assert_eq!(t.diagnostics, [(false, CHUNK, AGAIN)]);
    w.running();
}

#[test]
fn running_expiry_write() {
    for payload in [b"".as_slice(), FIRST] {
        let mut c = if payload.is_empty() {
            Case::ordered(natural(), 9)
        } else {
            live()
        };
        let deadline = future();
        c.on(move |_, w, token, t, e| {
            match e {
                Observed(Ok(ProcessStatus::Running)) if t.status == 1 => {
                    first_running(w, t);
                    assert!(!token.is_interrupted());
                    return Expire(deadline);
                },
                Written(0, Ok(4)) => w.check(&wire(payload)[..4]),
                _ => {},
            }
            Pass
        });
        let result = send_at(&mut c, payload, deadline);
        let t = c.trace();
        assert_eq!(t.writes, [(0, 4)]);
        assert_eq!(t.written, [Ok(4)]);
        assert!(t.polls.is_empty() && t.injected == 0);
        let after = [
            "expire",
            "clear",
            "write",
            "written",
            "batch",
            "diagnostic",
            "diagnosed",
        ];
        if payload.is_empty() {
            result.unwrap();
            assert_eq!(t.order, [RUNNING, &after, &["status", "running"]].concat());
            finish_live(&mut c);
        } else {
            assert!(matches!(result, Err(ExchangeError::Deadline)));
            assert_eq!(
                through_retire(&t),
                [
                    RUNNING,
                    &after,
                    &["batch", "diagnostic", "diagnosed", "due", "retire"]
                ]
                .concat()
            );
            assert_eq!(t.status, 1);
            c.killed();
        }
    }
    for expire in [false, true] {
        let mut c = live();
        let deadline = future();
        c.on(move |_, w, token, t, e| {
            if let Observed(Ok(ProcessStatus::Running)) = e {
                first_running(w, t);
                token.interrupt();
                if expire {
                    return Expire(deadline);
                }
            }
            Pass
        });
        assert!(matches!(
            send_at(&mut c, b"", deadline),
            Err(ExchangeError::Interrupted)
        ));
        let t = c.trace();
        assert!(t.writes.is_empty() && t.polls.is_empty());
        let transition: &[&str] = if expire { &["expire"] } else { &[] };
        assert_eq!(
            through_retire(&t),
            [RUNNING, transition, &["tripped", "retire"]].concat()
        );
        c.killed();
    }
}

#[test]
fn running_expiry_epipe() {
    let mut c = live();
    c.w.close(0);
    c.w.out(&pair());
    let deadline = future();
    c.on(move |x, w, token, t, e| {
        if let Observed(Ok(ProcessStatus::Running)) = e {
            first_running(w, t);
            readable(x);
            assert!(!token.is_interrupted());
            return Expire(deadline);
        }
        Pass
    });
    let err = send_at(&mut c, FIRST, deadline).unwrap_err();
    epipe(&c, &err);
    let t = c.trace();
    assert_eq!(t.writes, [(0, 4)]);
    assert_eq!(t.written, [Err(libc::EPIPE)]);
    assert!(t.polls.is_empty() && t.injected == 0 && t.accepted() == 0);
    assert_eq!(
        through_retire(&t),
        [RUNNING, &["expire", "clear", "write", "written", "retire"]].concat()
    );
    c.killed();
    ordered(&mut c);
}

mod send {
    use super::*;

    #[test]
    fn rejected_size_is_unsent_and_live() {
        let mut c = Case::ordered(natural(), FIRST.len());
        let err = send_at(&mut c, &[0; 10], Instant::now()).unwrap_err();
        assert!(matches!(
            frame(&err),
            FrameError::PayloadTooLarge { max_payload_len: 9 }
        ));
        assert_eq!(c.trace(), Trace::default());
        send_at(&mut c, FIRST, future()).unwrap();
        c.w.check(&wire(FIRST));
        finish_live(&mut c);
    }

    #[test]
    fn admission_failures_do_no_work_on_stdin() {
        for (fault, due, trip) in [
            (true, true, true),
            (false, true, false),
            (false, true, true),
            (false, false, true),
        ] {
            let mut c = live();
            if trip {
                c.token.interrupt();
            }
            if fault {
                c.on(|_, _, _, _, e| {
                    if matches!(e, Diagnostic(false, _)) {
                        Error(libc::EIO)
                    } else {
                        Pass
                    }
                });
            }
            let err =
                send_at(&mut c, FIRST, if due { Instant::now() } else { future() }).unwrap_err();
            if fault {
                diagnostic(&c, &err);
            } else if due {
                assert!(matches!(err, ExchangeError::Deadline));
            } else {
                assert!(matches!(err, ExchangeError::Interrupted));
            }
            same(&c.terminal().primary, &err);
            let t = c.trace();
            assert!(t.writes.is_empty() && t.polls.is_empty() && t.status == 0);
            assert!(t.order.starts_with(&["batch", "diagnostic", "diagnosed"]));
            c.killed();
            c.refused();
        }
    }

    #[test]
    fn short_progress_and_eintr_retry_or_interrupt() {
        for stop in [None, Some(1), Some(2), Some(4)] {
            let mut c = if stop.is_some() {
                live()
            } else {
                Case::ordered(natural(), 9)
            };
            c.on(move |_, _, token, t, e| match e {
                Write(0, _) => Limit(2),
                Write(2, _) if t.writes.len() == 2 => Error(libc::EINTR),
                Write(4, _) => Limit(2),
                Written(..) if stop == Some(t.written.len()) => {
                    token.interrupt();
                    Pass
                },
                _ => Pass,
            });
            let result = send_at(&mut c, FIRST, future());
            let t = c.trace();
            let n = stop.unwrap_or(5);
            assert_eq!(
                t.written,
                [Ok(2), Err(libc::EINTR), Ok(2), Ok(2), Ok(7)][..n]
            );
            assert_eq!(t.writes, [(0, 4), (2, 2), (2, 2), (4, 9), (6, 7)][..n]);
            assert!(t.polls.is_empty());
            assert_eq!(
                t.diagnostics.iter().filter(|(f, _, _)| !f).count(),
                2 * n + usize::from(stop.is_some())
            );
            sequence(
                &t,
                &[
                    "written",
                    "batch",
                    "diagnostic",
                    "diagnosed",
                    "batch",
                    "diagnostic",
                    "diagnosed",
                    "time",
                ],
            );
            if stop.is_some() {
                assert!(matches!(result, Err(ExchangeError::Interrupted)));
                assert_eq!(t.status, n);
                c.killed();
            } else {
                result.unwrap();
                c.w.check(&wire(FIRST));
                finish_live(&mut c);
            }
        }
    }

    #[test]
    fn final_drain_precedes_success_and_racing_controls() {
        for payload in [b"".as_slice(), FIRST] {
            for fail in [false, true] {
                let mut c = if fail {
                    live()
                } else {
                    Case::ordered(natural(), 9)
                };
                let deadline = future();
                c.on(move |_, w, token, t, e| match e {
                    Written(_, Ok(_)) if t.accepted() == 4 + payload.len() => {
                        w.check(&wire(payload));
                        token.interrupt();
                        Expire(deadline)
                    },
                    Diagnostic(false, _) if token.is_interrupted() && fail => Error(libc::EIO),
                    _ => Pass,
                });
                let result = send_at(&mut c, payload, deadline);
                let t = c.trace();
                assert!(c.token.is_interrupted());
                let end = ["written", "expire", "batch", "diagnostic", "diagnosed"];
                if fail {
                    diagnostic(&c, &result.unwrap_err());
                    assert!(through_retire(&t).ends_with(&[&end[..], &["retire"]].concat()));
                    c.killed();
                } else {
                    result.unwrap();
                    assert!(t
                        .order
                        .ends_with(&[&end[..], &["status", "running"]].concat()));
                    finish_live(&mut c);
                }
            }
        }
    }

    #[test]
    fn zero_and_fatal_writes_are_immediate() {
        for zero in [false, true] {
            let mut c = live();
            c.on(move |_, _, _, _, e| match e {
                Write(..) if zero => WriteZero,
                Write(..) => Error(libc::EIO),
                Diagnostic(true, _) => Error(libc::EBADF),
                _ => Pass,
            });
            let err = send_at(&mut c, FIRST, future()).unwrap_err();
            let FrameError::Write(source) = frame(&err) else {
                panic!("{err:?}")
            };
            if zero {
                assert_eq!(source.kind(), io::ErrorKind::WriteZero);
            } else {
                assert_eq!(source.raw_os_error(), Some(libc::EIO));
            }
            same(&c.terminal().primary, &err);
            assert!(!c.x.broken_input());
            assert_eq!(
                c.x.diagnostic_error().unwrap().raw_os_error(),
                Some(libc::EBADF)
            );
            assert!(through_retire(&c.trace()).ends_with(&["write", "written", "retire"]));
            c.killed();
        }
    }
}

mod receive {
    use super::*;

    #[test]
    fn empty_parser_attempts_before_deadline_but_not_before_token() {
        for (ready, trip) in [(false, false), (true, false), (true, true)] {
            let mut c = live();
            if ready {
                c.w.out(&pair());
            }
            if trip {
                c.token.interrupt();
            }
            let err = recv(&mut c, Instant::now()).unwrap_err();
            let t = c.trace();
            if trip {
                assert!(matches!(err, ExchangeError::Interrupted));
                assert_eq!(through_retire(&t), ["tripped", "retire"]);
            } else {
                assert!(matches!(err, ExchangeError::Deadline));
                assert_eq!(t.reads, [(0, 0, 4)]);
                assert_eq!(t.results, [if ready { Ok(4) } else { AGAIN }]);
                assert!(t.order.starts_with(&["clear", "read", "result"]));
                assert!(through_retire(&t).ends_with(&[
                    "batch",
                    "diagnostic",
                    "diagnosed",
                    "due",
                    "retire"
                ]));
            }
            assert!(t.status == 0 && t.polls.is_empty() && t.decodes == 0 && t.reserves.is_empty());
            c.killed();
            if ready {
                ordered(&mut c);
            }
        }
    }

    #[test]
    fn fatal_read_and_reservation_keep_typed_source() {
        for stage in ["header", "body", "reserve"] {
            let mut c = live();
            c.w.out(&pair());
            c.on(move |_, _, _, t, e| match e {
                Read(_) if stage == "header" || stage == "body" && t.decodes == 1 => {
                    Error(libc::EIO)
                },
                Reserve(_) if stage == "reserve" => Overflow,
                Diagnostic(true, _) => Error(libc::EBADF),
                _ => Pass,
            });
            let deadline = if stage == "header" {
                Instant::now()
            } else {
                future()
            };
            let err = recv(&mut c, deadline).unwrap_err();
            match (stage, frame(&err)) {
                ("header", FrameError::ReadHeader(e)) | ("body", FrameError::ReadBody(e)) => {
                    assert_eq!(e.raw_os_error(), Some(libc::EIO));
                    assert!(through_retire(&c.trace()).ends_with(&["read", "result", "retire"]));
                },
                ("reserve", FrameError::ReadReserve(_)) => {
                    assert!(through_retire(&c.trace()).ends_with(&["reserve", "retire"]))
                },
                _ => panic!("{err:?}"),
            }
            assert!(std::error::Error::source(frame(&err)).is_some());
            assert!(!c.x.stdout_eof());
            same(&c.terminal().primary, &err);
            same(c.x.inbound_error().unwrap(), &err);
            same(&c.stored(), &err);
            c.killed();
        }
    }

    #[test]
    fn retained_bytes_then_diagnostics_then_time_then_decode_then_token() {
        // Every case trips a clone at the positive read, including the
        // four clear diagnostic/time cases that isolate token precedence.
        for kind in ["invalid", "empty", "header", "body"] {
            for (fault, due) in [(true, true), (true, false), (false, true), (false, false)] {
                let payload: &[u8] = match kind {
                    "invalid" => b"0123456789",
                    "empty" => b"",
                    _ => FIRST,
                };
                let complete = matches!(kind, "empty" | "body");
                let mut c = if complete && !fault && !due {
                    Case::ordered(natural(), 9)
                } else {
                    live()
                };
                let bytes = [wire(payload), wire(NEXT)].concat();
                c.w.out(&bytes);
                let n = if kind == "body" {
                    wire(payload).len()
                } else {
                    4
                };
                let deadline = future();
                c.on(move |x, _, token, t, e| match e {
                    Committed(_) if t.stdout() == n => {
                        assert_eq!(x.cursor.header, wire(payload)[..4]);
                        assert_eq!(x.cursor.body, &payload[..n - 4]);
                        token.interrupt();
                        if due {
                            Expire(deadline)
                        } else {
                            Pass
                        }
                    },
                    Diagnostic(false, _) if fault && token.is_interrupted() => Error(libc::EIO),
                    _ => Pass,
                });
                let result = recv(&mut c, deadline);
                let t = c.trace();
                assert!(c.token.is_interrupted());
                assert_eq!(t.injected, usize::from(fault));
                assert_eq!(t.stdout(), n);
                assert_eq!(t.reads.len(), 1 + usize::from(kind == "body"));
                assert!(t.polls.is_empty());
                assert_eq!(t.reserves.len(), usize::from(kind == "body"));
                assert_eq!(t.decodes, usize::from(kind == "body" || !fault && !due));
                let end = &t.order[t.order.iter().rposition(|s| *s == "commit").unwrap()..];
                let prefix = if due {
                    &["commit", "expire"][..]
                } else {
                    &["commit"][..]
                };
                let drain = [prefix, &["batch", "diagnostic", "diagnosed"]].concat();
                assert!(end.starts_with(&drain));
                let after = &end[drain.len()..];
                if fault || due {
                    let err = result.unwrap_err();
                    if fault {
                        diagnostic(&c, &err);
                        assert_eq!(after[0], "retire");
                    } else {
                        assert!(matches!(err, ExchangeError::Deadline));
                        assert!(after.starts_with(&["due", "retire"]));
                    }
                    assert!(c.x.inbound_error().is_none());
                    assert_eq!(c.x.cursor.used, 4);
                    assert_eq!(c.x.cursor.header, bytes[..4]);
                    assert_eq!(c.x.cursor.body, &bytes[4..n]);
                    assert_eq!(c.x.cursor.length, (kind == "body").then_some(9));
                    c.killed();
                } else if complete {
                    assert_eq!(result.unwrap(), payload);
                    assert!(
                        after.starts_with(&["time"]) && after.ends_with(&["status", "running"])
                    );
                    assert!(!after.contains(&"tripped"));
                } else if kind == "invalid" {
                    let err = result.unwrap_err();
                    assert!(after.starts_with(&["time", "decode", "retire"]));
                    same(&c.terminal().primary, &err);
                    c.killed();
                } else {
                    assert!(matches!(result, Err(ExchangeError::Interrupted)));
                    assert!(after.starts_with(&["time", "decode", "tripped", "retire"]));
                    c.killed();
                }
                if kind == "invalid" {
                    let err = c.receive().unwrap_err();
                    assert!(matches!(
                        frame(&err),
                        FrameError::PayloadTooLarge { max_payload_len: 9 }
                    ));
                    same(c.x.inbound_error().unwrap(), &err);
                    same(&c.stored(), &err);
                    let t = c.trace();
                    assert_eq!(t.results, [Ok(4)]);
                    assert!(t.polls.is_empty() && t.reserves.is_empty());
                    assert_eq!(t.decodes, 1);
                } else {
                    if fault || due || !complete {
                        assert_eq!(c.receive().unwrap(), payload);
                    }
                    assert_eq!(c.receive().unwrap(), NEXT);
                    assert_eq!(c.trace().stdout(), bytes.len());
                    if c.x.terminal().is_none() {
                        finish_live(&mut c);
                    }
                }
            }
        }
    }

    #[test]
    fn exact_interrupted_prefix_resumes_only_with_fresh_controls() {
        for prefix in [2, 4, 6] {
            let mut c = live();
            c.w.out(&pair()[..prefix]);
            c.on(move |x, w, token, t, e| {
                if matches!(e, Committed(_)) && t.stdout() == prefix {
                    w.out(&pair()[prefix..]);
                    readable(x);
                    token.interrupt();
                }
                Pass
            });
            assert!(matches!(
                recv(&mut c, future()),
                Err(ExchangeError::Interrupted)
            ));
            c.killed();
            let t = c.trace();
            assert_eq!(
                t.results,
                if prefix == 6 {
                    vec![Ok(4), Ok(2)]
                } else {
                    vec![Ok(prefix)]
                }
            );
            assert_eq!(t.reads.len(), t.results.len());
            assert_eq!(t.status, usize::from(prefix == 6));
            assert_eq!(t.reserves.len(), usize::from(prefix == 6));
            assert!(t.polls.is_empty());
            assert!(through_retire(&t).ends_with(&["tripped", "retire"]));
            let cur = &c.x.cursor;
            assert_eq!(cur.used, prefix.min(4));
            assert_eq!(&cur.header[..cur.used], &pair()[..cur.used]);
            assert_eq!(cur.length, (prefix >= 4).then_some(9));
            assert_eq!(cur.body, &pair()[4..prefix.max(4)]);
            assert_eq!(cur.body.capacity() == 0, prefix <= 4);
            assert!(matches!(
                c.x.receive(future(), &c.token),
                Err(ExchangeError::Interrupted)
            ));
            assert!(matches!(
                c.x.receive(Instant::now(), &Interrupt::default()),
                Err(ExchangeError::Deadline)
            ));
            assert_eq!(c.trace().reads, t.reads);
            assert_eq!(c.trace().reserves, t.reserves);
            ordered(&mut c);
            assert_eq!(c.trace().reserves, [9, 4]);
        }
    }

    #[test]
    fn interruption_during_reservation_stops_before_body_read() {
        let mut c = live();
        c.w.out(&pair());
        c.on(|_, _, token, _, e| {
            if let Reserve(9) = e {
                token.interrupt();
            }
            Pass
        });
        assert!(matches!(
            recv(&mut c, future()),
            Err(ExchangeError::Interrupted)
        ));
        c.killed();
        let t = c.trace();
        assert_eq!(t.reads, [(0, 0, 4)]);
        assert_eq!(t.reserves, [9]);
        assert!(through_retire(&t).ends_with(&["reserve", "time", "tripped", "retire"]));
        ordered(&mut c);
        assert_eq!(c.trace().reserves, [9, 4]);
    }

    #[test]
    fn terminal_progress_can_defer_header_and_complete_body() {
        let mut c = live();
        c.w.out(&pair());
        assert!(matches!(
            send_at(&mut c, FIRST, Instant::now()),
            Err(ExchangeError::Deadline)
        ));
        c.killed();
        let owner = c.trace().native;
        for size in [4, 13] {
            let deadline = future();
            c.on(move |_, _, _, t, e| {
                if matches!(e, Committed(_)) && t.stdout() == size {
                    Expire(deadline)
                } else {
                    Pass
                }
            });
            assert!(matches!(
                recv(&mut c, deadline),
                Err(ExchangeError::Deadline)
            ));
            assert_eq!(c.trace().stdout(), size);
            assert_eq!(c.trace().decodes, usize::from(size == 13));
            assert_eq!(c.x.cursor.ready(), size == 13);
        }
        let before = c.trace();
        c.token.interrupt();
        assert_eq!(recv(&mut c, Instant::now()).unwrap(), FIRST);
        assert_eq!(before, c.trace());
        assert_eq!(c.receive().unwrap(), NEXT);
        assert_eq!(c.trace().native, owner);
    }
}

mod closures {
    use super::*;

    #[test]
    fn live_eof_records_boundary_or_truncation_even_on_drain_failure() {
        for n in [0, 2, 6] {
            for fail in [false, true] {
                let mut c = live();
                if n > 0 {
                    c.w.out(&pair()[..n]);
                }
                c.w.close(1);
                c.on(move |x, w, _, _, e| {
                    if matches!(e, Diagnostic(false, _)) && x.stdout_eof() {
                        w.running();
                        if fail {
                            return Error(libc::EIO);
                        }
                    }
                    Pass
                });
                let err = recv(&mut c, if n == 0 { Instant::now() } else { future() }).unwrap_err();
                assert!(c.x.stdout_eof() && !c.x.broken_input());
                assert!(c.terminal().closure.is_none() && c.trace().polls.is_empty());
                assert!(through_retire(&c.trace()).ends_with(&[
                    "read",
                    "result",
                    "batch",
                    "diagnostic",
                    "diagnosed",
                    "retire"
                ]));
                same(&c.terminal().primary, &err);
                if fail {
                    diagnostic(&c, &err);
                }
                if n == 0 {
                    assert!(c.x.inbound_error().is_none());
                }
                if n > 0 || !fail {
                    let fault = c.x.inbound_error().unwrap_or(&err);
                    let source = match frame(fault) {
                        FrameError::ReadHeader(e) if n < 4 => e,
                        FrameError::ReadBody(e) if n > 4 => e,
                        _ => panic!("{fault:?}"),
                    };
                    assert_eq!(source.kind(), io::ErrorKind::UnexpectedEof);
                    if !fail {
                        same(fault, &err);
                    }
                }
                let stored = c.stored();
                same(c.x.inbound_error().unwrap_or(&err), &stored);
                c.killed();
            }
        }
    }

    #[test]
    fn real_epipe_stays_primary_through_late_diagnostics_and_eof() {
        let mut c = live();
        c.w.close(0);
        c.w.out(&pair());
        c.on(|_, w, _, _, e| match e {
            Written(_, Err(libc::EPIPE)) => {
                w.running();
                Pass
            },
            Diagnostic(true, _) => Error(libc::EIO),
            _ => Pass,
        });
        let err = send_at(&mut c, FIRST, future()).unwrap_err();
        epipe(&c, &err);
        assert!(through_retire(&c.trace()).ends_with(&["write", "written", "retire"]));
        assert!(c.trace().polls.is_empty());
        assert_eq!(
            c.x.diagnostic_error().unwrap().raw_os_error(),
            Some(libc::EIO)
        );
        c.killed();
        ordered(&mut c);
        assert!(c.x.broken_input() && c.x.stdout_eof());
        same(&c.terminal().primary, &err);
    }
}

mod poll {
    use super::*;

    fn running_expiry(fault: bool) {
        let mut c = live();
        let _writers = (c.w.hold(1), c.w.hold(2));
        let deadline = future();
        c.on(move |x, w, token, t, e| {
            assert!(!token.is_interrupted());
            match e {
                Observed(Ok(ProcessStatus::Running)) => {
                    first_running(w, t);
                    assert_eq!(t.reads, [(0, 0, HEADER_LEN)]);
                    assert_eq!(t.results, [AGAIN]);
                    assert_eq!(t.deadlines, [deadline]);
                    assert_eq!(
                        t.order,
                        [&["clear", "read", "result"][..], RUNNING].concat()
                    );
                    Expire(deadline)
                },
                Diagnostic(false, _) if t.running == 1 => {
                    assert_eq!(t.diagnostics.len(), 1);
                    assert_eq!(x.hook.clock.get(), Some(deadline));
                    assert!(t.order.ends_with(&[
                        "running",
                        "expire",
                        "skip",
                        "batch",
                        "diagnostic"
                    ]));
                    assert_eq!(mask(x.output.as_ref().unwrap()), 0);
                    assert_eq!(mask(x.stderr.as_ref().unwrap()), 0);
                    w.running();
                    if fault {
                        Error(libc::EIO)
                    } else {
                        Pass
                    }
                },
                Retire(primary, None) => {
                    w.running();
                    assert_eq!(
                        t.native,
                        [Operation::Observe(WaitStage::Status, w.pid, false)]
                    );
                    assert!(matches!(
                        (fault, primary),
                        (true, ExchangeError::Diagnostics(_)) | (false, ExchangeError::Deadline)
                    ));
                    Pass
                },
                _ => Pass,
            }
        });
        let err = recv(&mut c, deadline).unwrap_err();
        let t = c.trace();
        let tail: &[&str] = if fault {
            &["retire"]
        } else {
            &["due", "retire"]
        };
        assert_eq!(
            through_retire(&t),
            [
                &["clear", "read", "result"][..],
                RUNNING,
                &["expire", "skip", "batch", "diagnostic", "diagnosed"],
                tail
            ]
            .concat()
        );
        assert_eq!(t.reads, [(0, 0, 4)]);
        assert_eq!(t.results, [AGAIN]);
        assert_eq!(
            t.diagnostics[..2],
            [
                (false, CHUNK, AGAIN),
                (false, CHUNK, if fault { Err(libc::EIO) } else { AGAIN })
            ]
        );
        assert_eq!(t.injected, usize::from(fault));
        assert_eq!(t.status, 1);
        assert!(!c.token.is_interrupted() && !c.x.stdout_eof() && !c.x.broken_input());
        assert!(t.polls.is_empty() && t.decodes == 0 && t.reserves.is_empty());
        assert!(c.x.cursor.used == 0 && c.x.cursor.body.is_empty() && c.x.cursor.length.is_none());
        same(&c.terminal().primary, &err);
        if fault {
            diagnostic(&c, &err);
        } else {
            assert!(matches!(err, ExchangeError::Deadline));
            assert!(c.x.diagnostic_error().is_none());
        }
        c.killed();
    }

    #[test]
    fn running_expiry_clean() {
        running_expiry(false);
    }

    #[test]
    fn running_expiry_diagnostic() {
        running_expiry(true);
    }

    #[test]
    fn interrupted_syscall_and_poll_must_clear_live_checks_to_retry() {
        for poll in [false, true] {
            for cutoff in ["none", "deadline", "token", "diagnostic"] {
                let mut c = if cutoff == "none" {
                    Case::ordered(natural(), 9)
                } else {
                    live()
                };
                let deadline = future();
                c.on(move |_, w, token, t, e| {
                    match e {
                        Read(_) if !poll && t.reads.len() == 1 => return Error(libc::EINTR),
                        Poll(..) if poll && t.polls.len() == 1 => return Error(libc::EINTR),
                        ReadResult(Err(libc::EINTR)) | Polled(_, _, Err(libc::EINTR)) => {
                            w.out(&pair());
                            match cutoff {
                                "deadline" => return Expire(deadline),
                                "token" => token.interrupt(),
                                _ => {},
                            }
                        },
                        Diagnostic(false, _) if t.injected == 1 && cutoff == "diagnostic" => {
                            return Error(libc::EIO)
                        },
                        _ => {},
                    }
                    Pass
                });
                let result = recv(&mut c, deadline);
                let t = c.trace();
                let tag = if poll { "polled" } else { "result" };
                assert_eq!(t.polls.len(), usize::from(poll));
                assert_eq!(t.injected, 1 + usize::from(cutoff == "diagnostic"));
                if poll {
                    assert_eq!(t.polls[0].2, Err(libc::EINTR));
                    assert_eq!(t.results[0], AGAIN);
                    sequence(&t, &["running", "budget", "clear", "poll", "polled"]);
                } else {
                    assert_eq!(t.results[0], Err(libc::EINTR));
                }
                if cutoff == "none" {
                    assert_eq!(result.unwrap(), FIRST);
                    sequence(
                        &t,
                        &[
                            tag,
                            "batch",
                            "diagnostic",
                            "diagnosed",
                            "time",
                            "clear",
                            "status",
                            "running",
                            "time",
                            "clear",
                            "read",
                        ],
                    );
                    assert_eq!(c.receive().unwrap(), NEXT);
                    finish_live(&mut c);
                } else {
                    assert_eq!(t.reads, [(0, 0, 4)]);
                    assert_eq!(t.status, usize::from(poll));
                    let err = result.unwrap_err();
                    match cutoff {
                        "token" => assert!(matches!(err, ExchangeError::Interrupted)),
                        "deadline" => assert!(matches!(err, ExchangeError::Deadline)),
                        _ => diagnostic(&c, &err),
                    }
                    assert!(through_retire(&t).contains(&"diagnosed"));
                    c.killed();
                    ordered(&mut c);
                }
            }
        }
    }

    #[test]
    fn readiness_timeout_and_hup_reenter_live_checkpoint() {
        for mode in [
            "ready",
            "timeout",
            "hup",
            "trip",
            "due",
            "pre_fault",
            "post_fault",
        ] {
            let mut c = if matches!(mode, "ready" | "timeout") {
                Case::ordered(natural(), 9)
            } else {
                live()
            };
            let deadline = future();
            c.on(move |_, w, token, t, e| match e {
                Diagnostic(false, _)
                    if mode == "pre_fault" || mode == "post_fault" && !t.polls.is_empty() =>
                {
                    Error(libc::EIO)
                },
                Poll(..) => {
                    assert_eq!(t.polls.len(), 1);
                    match mode {
                        "hup" => w.close(1),
                        "timeout" => {},
                        _ => w.out(&pair()),
                    }
                    Pass
                },
                Polled(_, fds, Ok(n)) => {
                    w.running();
                    match mode {
                        "timeout" => {
                            assert_eq!(n, 0);
                            w.out(&pair());
                        },
                        "hup" => assert_ne!(fds[0].revents & libc::POLLHUP, 0),
                        _ => assert_ne!(fds[0].revents & libc::POLLIN, 0),
                    }
                    if matches!(mode, "trip" | "due" | "post_fault") {
                        token.interrupt();
                    }
                    if matches!(mode, "due" | "post_fault") {
                        Expire(deadline)
                    } else {
                        Pass
                    }
                },
                _ => Pass,
            });
            let result = recv(&mut c, deadline);
            let t = c.trace();
            assert_eq!(t.results[0], AGAIN);
            if mode != "pre_fault" {
                assert_eq!(t.polls.len(), 1);
                assert_eq!(t.polls[0].0, [PipeStream::Stdout, PipeStream::Stderr]);
                assert_eq!(&t.order[3..10], RUNNING);
            }
            if matches!(mode, "timeout" | "ready" | "hup") {
                sequence(
                    &t,
                    &[
                        "polled",
                        "batch",
                        "diagnostic",
                        "diagnosed",
                        "time",
                        "clear",
                        "status",
                        "running",
                        "time",
                        "clear",
                        "read",
                    ],
                );
                if mode == "hup" {
                    assert!(result.is_err() && c.x.stdout_eof());
                    assert_eq!(t.results, [AGAIN, Ok(0)]);
                    c.killed();
                } else {
                    assert_eq!(result.unwrap(), FIRST);
                    finish_live(&mut c);
                }
            } else {
                let err = result.unwrap_err();
                assert_eq!(t.reads, [(0, 0, 4)]);
                assert_eq!(t.status, usize::from(mode != "pre_fault"));
                assert!(!c.x.stdout_eof());
                match mode {
                    "trip" => assert!(matches!(err, ExchangeError::Interrupted)),
                    "due" => assert!(matches!(err, ExchangeError::Deadline)),
                    _ => diagnostic(&c, &err),
                }
                c.killed();
            }
        }
    }

    #[test]
    fn poll_source_and_invalid_stream_are_distinct() {
        for stream in [None, Some(PipeStream::Stdout), Some(PipeStream::Stderr)] {
            let mut c = live();
            c.on(move |_, _, _, _, e| {
                if matches!(e, Poll(..)) {
                    stream.map_or(Error(libc::EIO), Invalid)
                } else {
                    Pass
                }
            });
            let err = recv(&mut c, future()).unwrap_err();
            same(&c.terminal().primary, &err);
            match (stream, &err) {
                (Some(a), ExchangeError::InvalidDescriptor(b)) => assert_eq!(a, *b),
                (None, ExchangeError::Poll(e)) => assert_eq!(e.raw_os_error(), Some(libc::EIO)),
                _ => panic!("{err:?}"),
            }
            assert_eq!(
                c.x.inbound_error().is_some(),
                stream == Some(PipeStream::Stdout)
            );
            assert!(!c.x.stdout_eof());
            assert!(through_retire(&c.trace()).ends_with(&["poll", "polled", "retire"]));
            c.killed();
        }
    }
}

#[test]
fn quiet_exit() {
    let mut c = Case::ordered(natural(), 9);
    let _writers = (c.w.hold(1), c.w.hold(2));
    c.on(|x, w, _, t, e| {
        match e {
            Poll(..) => {
                first_quiet_poll(t);
                w.running();
            },
            Polled(_, _, Ok(0)) => {
                assert_eq!(t.polls[0].3, [0, 0]);
                w.exit();
                assert_eq!(mask(x.output.as_ref().unwrap()), 0);
                assert_eq!(mask(x.stderr.as_ref().unwrap()), 0);
            },
            Read(_) if t.reads.len() == 2 => {
                assert_reaped(w.pid);
                assert_eq!(t.native.last(), Some(&Operation::Reap(w.pid)));
            },
            _ => {},
        }
        Pass
    });
    assert!(matches!(
        recv(&mut c, future()),
        Err(ExchangeError::Exited(NativeExit::Exited(EXIT)))
    ));
    c.exited();
    let t = c.trace();
    assert_eq!(t.results, [AGAIN, AGAIN]);
    assert_eq!(t.polls.len(), 1);
    assert_eq!(t.polls[0].2, Ok(0));
    assert_eq!(t.diagnostics[..2], [(false, CHUNK, AGAIN); 2]);
    assert!(through_retire(&t).ends_with(&[
        "polled",
        "batch",
        "diagnostic",
        "diagnosed",
        "time",
        "clear",
        "status",
        "observed",
        "retire"
    ]));
    assert!(!c.x.stdout_eof() && c.x.output.is_none());
    c.stored();
}

fn first_quiet_poll(t: &Trace) {
    assert_eq!(t.results, [AGAIN]);
    assert_eq!(t.polls.len(), 1);
    assert_eq!(t.polls[0].0, [PipeStream::Stdout, PipeStream::Stderr]);
    assert!(t.order.ends_with(&["running", "budget", "clear", "poll"]));
}

#[test]
fn prefix_exit() {
    for prefix in [2, 6] {
        let mut c = Case::ordered(natural(), 9);
        c.w.out(&pair()[..prefix]);
        let _err = c.w.hold(2);
        c.on(move |x, w, _, t, e| {
            match e {
                Committed(2) if t.stdout() == prefix => {
                    assert!(!x.cursor.ready());
                    w.out(&pair()[prefix..]);
                    w.exit();
                    readable(x);
                },
                Read(_) if t.stdout() == prefix => {
                    assert_reaped(w.pid);
                    assert_eq!(t.native.last(), Some(&Operation::Reap(w.pid)));
                    readable(x);
                },
                _ => {},
            }
            Pass
        });
        assert_eq!(recv(&mut c, future()).unwrap(), FIRST);
        c.exited();
        let t = c.trace();
        assert!(t.polls.is_empty());
        assert!(through_retire(&t).ends_with(&[
            "commit",
            "batch",
            "diagnostic",
            "diagnosed",
            "time",
            "clear",
            "status",
            "observed",
            "retire"
        ]));
        assert_eq!(t.stdout(), wire(FIRST).len());
        assert_eq!(c.receive().unwrap(), NEXT);
        c.receive().unwrap_err();
        assert!(c.x.stdout_eof());
    }
}

#[test]
fn final_send_exit() {
    let mut c = Case::ordered(natural(), 9);
    let deadline = future();
    c.on(move |x, w, token, _, e| {
        if let Written(4, Ok(9)) = e {
            w.check(&wire(FIRST));
            w.out(&pair());
            w.err(b"final");
            w.exit();
            readable(x);
            token.interrupt();
            return Expire(deadline);
        }
        Pass
    });
    send_at(&mut c, FIRST, deadline).unwrap();
    c.exited();
    let t = c.trace();
    assert!(t.reads.is_empty() && t.polls.is_empty());
    assert_eq!(t.written, [Ok(4), Ok(9)]);
    assert_eq!(c.x.diagnostics(), b"final");
    assert!(through_retire(&t).ends_with(&[
        "written",
        "expire",
        "batch",
        "diagnostic",
        "diagnosed",
        "diagnostic",
        "diagnosed",
        "status",
        "observed",
        "retire"
    ]));
    ordered(&mut c);
    drop(c.x);
    assert!(c.w.guard.context.take_trace().is_empty());
}

mod backpressure {
    use super::*;

    #[test]
    fn real_short_write_full_pipe_quiet_poll_then_byte_checked_retry() {
        for interrupt_poll in [false, true] {
            let mut c = Case::ordered(natural(), BULK);
            c.on(move |_, w, _, t, e| {
                if let Poll(streams, ..) = e
                    && t.polls.len() == 1
                {
                    assert_eq!(streams, [PipeStream::Stdin, PipeStream::Stderr]);
                    assert_eq!(t.written.last(), Some(&AGAIN));
                    assert!(t.written[1].is_ok_and(|n| n > 0 && n < BULK));
                    assert_eq!(t.writes[1], (4, BULK));
                    assert!(t.accepted() > 4 && t.accepted() < BULK + 4);
                    w.running();
                    if interrupt_poll {
                        return Error(libc::EINTR);
                    }
                }
                if let Polled(_, _, result) = e
                    && t.polls.len() == 1
                {
                    if interrupt_poll {
                        assert_eq!(result, Err(libc::EINTR));
                    } else {
                        assert_eq!(result, Ok(0));
                        assert_eq!(t.polls[0].3, [0, 0]);
                    }
                    w.running();
                    w.request(&format!("bulk {BULK}"));
                }
                Pass
            });
            send_at(&mut c, &vec![b'x'; BULK], future()).unwrap();
            assert_eq!(c.w.count(), BULK + 4);
            let t = c.trace();
            assert_eq!(t.injected, usize::from(interrupt_poll));
            assert_eq!(t.accepted(), BULK + 4);
            assert!(t.reads.is_empty());
            sequence(
                &t,
                &[
                    "written",
                    "budget",
                    "clear",
                    "poll",
                    "polled",
                    "batch",
                    "diagnostic",
                    "diagnosed",
                    "batch",
                    "diagnostic",
                    "diagnosed",
                    "time",
                    "clear",
                    "status",
                    "running",
                    "clear",
                    "write",
                ],
            );
            finish_live(&mut c);
        }
    }

    #[test]
    fn blocked_cutoff_before_or_after_wait_never_retries_write() {
        for mode in [
            "skip",
            "skip_fault",
            "skip_token",
            "timeout",
            "trip",
            "eintr",
            "fault",
            "fatal",
            "invalid",
        ] {
            let mut c = Case::ordered(Config::cleanup_live(), BULK);
            let deadline = future();
            c.on(move |_, w, token, t, e| match e {
                Written(_, Err(libc::EAGAIN)) => {
                    w.running();
                    if mode == "skip_token" {
                        token.interrupt();
                        Pass
                    } else if mode.starts_with("skip") {
                        Expire(deadline)
                    } else {
                        Pass
                    }
                },
                Poll(..) => {
                    assert_eq!(t.polls.len(), 1);
                    match mode {
                        "eintr" => Error(libc::EINTR),
                        "fatal" => Error(libc::EIO),
                        "invalid" => Invalid(PipeStream::Stdin),
                        _ => Pass,
                    }
                },
                Polled(_, _, result) if !matches!(mode, "fatal" | "invalid") => {
                    if mode == "eintr" {
                        assert_eq!(result, Err(libc::EINTR));
                    } else {
                        assert_eq!(result, Ok(0));
                    }
                    if mode == "timeout" {
                        Expire(deadline)
                    } else {
                        token.interrupt();
                        Pass
                    }
                },
                Diagnostic(false, _)
                    if mode.ends_with("fault") && t.written.last() == Some(&AGAIN) =>
                {
                    Error(libc::EIO)
                },
                _ => Pass,
            });
            let err = send_at(&mut c, &vec![b'x'; BULK], deadline).unwrap_err();
            let t = c.trace();
            assert_eq!(t.polls.len(), usize::from(!mode.starts_with("skip")));
            assert_eq!(t.written.last(), Some(&AGAIN));
            assert_eq!(t.writes.len(), t.written.len());
            assert_eq!(t.status, t.writes.len());
            assert!(t.accepted() > 4 && t.accepted() < BULK + 4 && !c.x.broken_input());
            match mode {
                "fatal" => assert!(
                    matches!(err,ExchangeError::Poll(ref e) if e.raw_os_error()==Some(libc::EIO))
                ),
                "invalid" => assert!(matches!(
                    err,
                    ExchangeError::InvalidDescriptor(PipeStream::Stdin)
                )),
                "skip_fault" | "fault" => diagnostic(&c, &err),
                "timeout" | "skip" => assert!(matches!(err, ExchangeError::Deadline)),
                _ => assert!(matches!(err, ExchangeError::Interrupted)),
            }
            if mode.starts_with("skip") && mode != "skip_token" {
                sequence(
                    &t,
                    &[
                        "written",
                        "expire",
                        "skip",
                        "batch",
                        "diagnostic",
                        "diagnosed",
                    ],
                );
            }
            same(&c.terminal().primary, &err);
            c.killed();
        }
    }

    #[test]
    fn elapsed_deadline_bounds_full_live_stdin() {
        let mut c = Case::ordered(Config::cleanup_live(), BULK);
        let bytes = vec![b'x'; BULK];
        let deadline = soon();
        assert!(matches!(
            send_at(&mut c, &bytes, deadline),
            Err(ExchangeError::Deadline)
        ));
        assert!(Instant::now() >= deadline);
        let t = c.trace();
        assert!(!t.polls.is_empty() && t.injected == 0);
        assert!(t
            .polls
            .iter()
            .all(|(_, _, r, fds)| *r == Ok(0) && fds == &[0, 0]));
        assert_eq!(t.written.last(), Some(&AGAIN));
        c.killed();
    }

    #[test]
    fn closed_reader_wakes_writer_before_actual_epipe() {
        let mut c = Case::ordered(Config::cleanup_live(), BULK);
        c.on(|x, w, _, t, e| {
            match e {
                Poll(..) => {
                    assert_eq!(t.written.last(), Some(&AGAIN));
                    assert_eq!(t.polls.len(), 1);
                    w.out(&pair());
                    w.close(0);
                },
                Polled(_, fds, Ok(1)) => {
                    assert_ne!(fds[0].revents & (libc::POLLERR | libc::POLLHUP), 0);
                    assert!(!x.broken_input());
                    w.running();
                },
                Write(offset, _) if !t.polls.is_empty() => {
                    assert!(!x.broken_input());
                    assert_eq!(offset, t.accepted());
                    w.running();
                },
                _ => {},
            }
            Pass
        });
        let err = send_at(&mut c, &vec![b'x'; BULK], future()).unwrap_err();
        epipe(&c, &err);
        let t = c.trace();
        assert_eq!(t.polls[0].2, Ok(1));
        assert!(t.written.ends_with(&[AGAIN, Err(libc::EPIPE)]));
        assert!(through_retire(&t).ends_with(&["running", "clear", "write", "written", "retire"]));
        c.killed();
        ordered(&mut c);
    }

    #[test]
    fn bounded_diagnostics_drain_past_retained_prefix() {
        let mut c = Case::ordered(natural(), 9);
        let capacity = c.w.ask(&format!("fill 0 {BULK}"));
        assert!((1..BULK).contains(&capacity));
        let total = capacity + 2 * LIMIT;
        let mut accepted = capacity;
        let mut finishing = false;
        c.on(move |x, w, _, t, e| {
            match e {
                DiagnosticResult(false, Ok(n)) if !finishing => {
                    assert!(n > 0);
                    accepted = w.ask(&format!("fill {accepted} {total}"));
                },
                Status if !finishing => {
                    assert_eq!(t.diagnostics.len(), BATCH);
                    assert!(accepted > capacity && accepted < total);
                    assert_ne!(mask(x.stderr.as_ref().unwrap()) & libc::POLLIN, 0);
                    finishing = true;
                    w.request(&format!("finish {accepted} {total}"));
                },
                DiagnosticResult(false, Ok(n)) if n > 0 && t.stderr() == total => {
                    assert_eq!(w.count(), total);
                    w.out(&wire(FIRST));
                },
                _ => {},
            }
            Pass
        });
        assert_eq!(recv(&mut c, future()).unwrap(), FIRST);
        assert_eq!(c.trace().stderr(), total);
        assert_eq!(c.x.diagnostics(), pattern(LIMIT));
        finish_live(&mut c);
        assert_eq!(c.x.diagnostics(), pattern(LIMIT));
    }
}

mod cleanup {
    use super::*;
    use crate::supervisor::SignalStep;

    fn pending(c: &Case, stage: WaitStage) {
        assert!(matches!(&c.terminal().retirement.outcome,
            RetirementOutcome::Pending(PendingReason::Wait(f)) if f.stage==stage && f.error.raw_os_error()==Some(libc::EIO)));
    }

    #[test]
    fn pending_entry_keeps_partial_output_until_explicit_retry() {
        let mut c = Case::ordered(natural(), 9);
        c.w.close(0);
        c.w.err(b"early");
        c.w.out(&pair()[..6]);
        c.w.guard
            .fail_observe(WaitStage::RetirementEntry, libc::EIO);
        let err = send_at(&mut c, FIRST, future()).unwrap_err();
        epipe(&c, &err);
        pending(&c, WaitStage::RetirementEntry);
        assert!(c.terminal().retirement.observation.is_none());
        let pid = c.w.pid;
        let before = c.trace().native;
        assert_eq!(
            before,
            [
                Operation::Observe(WaitStage::Status, pid, false),
                Operation::Observe(WaitStage::RetirementEntry, pid, false)
            ]
        );
        same(&c.receive().unwrap_err(), &err);
        assert_eq!(c.x.cursor.body, b"ab");
        assert!(c.x.output.is_some() && !c.x.stdout_eof());
        assert_eq!(c.trace().results.last(), Some(&AGAIN));
        c.w.running();
        c.refused();
        c.w.out(&pair()[6..]);
        assert_eq!(c.receive().unwrap(), FIRST);
        assert_eq!(c.trace().native, before);
        assert!(c.trace().polls.is_empty());
        c.w.err(b"late");
        c.w.exit();
        c.x.retry_cleanup().unwrap();
        c.exited();
        assert_eq!(
            &c.trace().native[before.len()..],
            [
                Operation::Observe(WaitStage::RetirementEntry, pid, false),
                Operation::Signal(SignalStep::FinalGroup, -pid, libc::SIGKILL),
                Operation::Reap(pid),
            ]
        );
        assert_eq!(c.x.diagnostics(), b"earlylate");
        assert_eq!(c.receive().unwrap(), NEXT);
        same(&c.receive().unwrap_err(), &err);
        same(&c.terminal().primary, &err);
        assert!(c.x.stdout_eof() && c.x.broken_input());
    }

    #[test]
    fn pending_reap_retries_only_wait_and_preserves_faults() {
        let mut c = Case::ordered(
            Config {
                fail_reap_once: true,
                ..Config::cleanup_live()
            },
            9,
        );
        c.w.close(0);
        c.w.err(b"prefix");
        c.w.out(&pair()[..6]);
        c.w.close(1);
        let err = send_at(&mut c, FIRST, future()).unwrap_err();
        epipe(&c, &err);
        pending(&c, WaitStage::Reap);
        let killed = NativeExit::Signaled(libc::SIGKILL);
        let observation = c.terminal().retirement.observation;
        assert_eq!(observation.unwrap().exit, killed);
        c.w.witness(killed);
        let before = c.trace().native;
        assert_eq!(before.last(), Some(&Operation::Reap(c.w.pid)));
        let truncated = c.receive().unwrap_err();
        assert!(
            matches!(frame(&truncated),FrameError::ReadBody(e) if e.kind()==io::ErrorKind::UnexpectedEof)
        );
        assert!(c.x.stdout_eof() && c.x.broken_input());
        assert_eq!(c.trace().native, before);
        c.w.witness(killed);
        c.x.retry_cleanup().unwrap();
        c.killed();
        assert_eq!(
            &c.trace().native[before.len()..],
            [Operation::Reap(c.w.pid)]
        );
        assert_eq!(c.terminal().retirement.observation, observation);
        assert_eq!(c.x.diagnostics(), b"prefix");
        assert!(c.x.stdout_eof() && c.x.broken_input());
        same(&c.terminal().primary, &err);
        same(&c.stored(), &truncated);
        let after = c.trace();
        c.x.retry_cleanup().unwrap();
        assert_eq!(c.trace(), after);
        drop(c.x);
        assert!(c.w.guard.context.take_trace().is_empty());
    }

    #[test]
    fn lost_status_never_uses_wait_authority_again() {
        for send in [false, true] {
            let mut c = Case::ordered(natural(), 9);
            let _writer = c.w.hold(1);
            c.w.out(&pair());
            c.w.guard.fail_observe(WaitStage::Status, libc::ECHILD);
            if send {
                assert!(matches!(
                    send_at(&mut c, FIRST, future()),
                    Err(ExchangeError::Lost(_))
                ));
                assert!(c.trace().writes.is_empty());
            }
            assert_eq!(recv(&mut c, future()).unwrap(), FIRST);
            assert!(matches!(&c.terminal().retirement.outcome,
                RetirementOutcome::Lost(f) if f.stage==WaitStage::Status && f.error.raw_os_error()==Some(libc::ECHILD)));
            c.w.running();
            c.refused();
            assert_eq!(c.receive().unwrap(), NEXT);
            assert!(matches!(c.receive(), Err(ExchangeError::Lost(_))));
            assert!(!c.x.stdout_eof() && c.x.output.is_none());
            c.x.retry_cleanup().unwrap();
            assert_eq!(
                c.trace().native,
                [Operation::Observe(WaitStage::Status, c.w.pid, false)]
            );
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
    }

    #[test]
    fn status_error_stops_unfinished_work_but_preserves_completed_transfers() {
        for mode in ["prewrite", "prefix", "final_write", "final_read"] {
            let mut c = live();
            c.w.out(&pair());
            if matches!(mode, "prewrite" | "prefix") {
                c.w.guard.fail_observe(WaitStage::Status, libc::EIO);
            } else {
                c.on(move |_, w, _, _, e| {
                    if matches!(e, Written(4, Ok(9)) | Committed(9)) {
                        w.guard.fail_observe(WaitStage::Status, libc::EIO);
                    }
                    Pass
                });
            }
            let result = if matches!(mode, "prewrite" | "final_write") {
                send_at(&mut c, FIRST, future())
            } else {
                recv(&mut c, future()).map(|b| assert_eq!(b, FIRST))
            };
            assert!(
                matches!(&c.terminal().primary,ExchangeError::Status(f) if f.stage==WaitStage::Status && f.error.raw_os_error()==Some(libc::EIO))
            );
            if mode.starts_with("final") {
                result.unwrap();
            } else {
                same(&c.terminal().primary, &result.unwrap_err());
                assert!(c.trace().writes.is_empty() && c.trace().reserves.is_empty());
            }
            c.killed();
            if mode != "final_read" {
                assert_eq!(c.receive().unwrap(), FIRST);
            }
            assert_eq!(c.receive().unwrap(), NEXT);
        }
    }

    #[test]
    fn staged_reply_precedes_controls_and_signaled_exit_is_reaped() {
        let exit = NativeExit::Signaled(libc::SIGTERM);
        let mut c = Case::ordered(Config::terminal(exit), 9);
        c.w.out(&pair());
        // Seed a complete, validated slot without taking the reply.
        c.x.read_frame().unwrap();
        c.x.decode_header().unwrap();
        c.x.reserve_body().unwrap();
        c.x.read_frame().unwrap();
        assert!(c.x.cursor.ready());
        c.w.request("signal");
        c.w.witness(exit);
        c.token.interrupt();
        let before = c.trace();
        assert_eq!(recv(&mut c, Instant::now()).unwrap(), FIRST);
        c.reaped(exit);
        assert_eq!(c.trace().reads, before.reads);
        assert!(c.trace().tokens.is_empty() && c.trace().deadlines.is_empty());
        assert_eq!(c.receive().unwrap(), NEXT);
        assert!(matches!(c.receive(),Err(ExchangeError::Exited(e)) if e==exit));
    }

    #[test]
    fn quiet_after_reap_is_sticky_truncation_without_eof() {
        let mut c = Case::ordered(natural(), 9);
        let _writer = c.w.hold(1);
        c.w.out(&pair()[..6]);
        c.w.exit();
        let err = recv(&mut c, future()).unwrap_err();
        c.exited();
        assert!(
            matches!(frame(&err),FrameError::ReadBody(e) if e.kind()==io::ErrorKind::UnexpectedEof)
        );
        assert!(matches!(c.terminal().primary, ExchangeError::Exited(_)));
        assert_eq!(c.trace().results, [Ok(4), Ok(2), AGAIN]);
        assert!(!c.x.stdout_eof());
        same(&c.stored(), &err);
    }
}
