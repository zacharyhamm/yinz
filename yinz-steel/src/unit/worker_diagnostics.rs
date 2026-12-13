use super::*;
use std::io::Read;

const HOST: &[u8] =
    b"\x1eYINZ-STEEL/1 CallbackRequest HostCall EncodeReserve TryReserveError overflow\x1f\n";
const LATER: &[u8] =
    b"\x1eYINZ-STEEL/1 CallbackRequest HostCall EncodeReserve TryReserveError later\x1f\n";
const CAUSE: &str = "Steel worker CallbackRequest HostCall: serialize Steel worker frame: reserve frame encoding buffer (EncodeReserve): TryReserveError: overflow";

#[test]
fn terminal_record_stream_and_bounds() {
    assert_eq!(Record::new("overflow").bytes(), HOST);
    assert_eq!(Record::new("later").bytes(), LATER);
    for invalid in ["", "bad\n", "é", &"x".repeat(257)] {
        assert_eq!(Record::new(invalid).bytes(),
            b"\x1eYINZ-STEEL/1 CallbackRequest HostCall EncodeReserve TryReserveError detail unavailable\x1f\n");
    }
    for split in 0..=HOST.len() {
        let mut d = Diagnostics::default();
        d.feed(&HOST[..split]);
        if split < HOST.len() {
            assert_eq!(d.ordinary(), &HOST[..split]);
            assert!(d.terminal().is_none());
        }
        d.feed(&HOST[split..]);
        assert_eq!(d.terminal(), Some(CAUSE));
        assert!(d.ordinary().is_empty());
    }
    let bad = [
        &HOST[1..],
        &b"\xff\x1eYINZ-STEEL/2 CallbackRequest HostCall EncodeReserve TryReserveError x\x1f\n"[..],
        b"\x1eYINZ-STEEL/1 CallbackRequest Other EncodeReserve TryReserveError x\x1f\n",
        b"\x1eYINZ-STEEL/1 CallbackRequest HostCall ReadReserve TryReserveError x\x1f\n",
        b"\x1eYINZ-STEEL/1 CallbackRequest HostCall EncodeReserve TryReserveError \x1f\n",
        b"\x1eYINZ-STEEL/1 CallbackRequest HostCall EncodeReserve TryReserveError x\xff\x1f\n",
        b"\x1eYINZ-STEEL/1 CallbackRequest HostCall EncodeReserve TryReserveError x\n",
        format!(
            "\x1eYINZ-STEEL/1 CallbackRequest HostCall EncodeReserve TryReserveError {}\x1f\n",
            "x".repeat(257)
        )
        .as_bytes(),
        &HOST[..HOST.len() - 1],
    ]
    .concat();
    let mut d = Diagnostics::default();
    for b in [&bad[..], HOST, LATER, b"after", HOST].concat() {
        d.feed(&[b]);
    }
    assert_eq!(d.terminal(), Some(CAUSE));
    assert_eq!(d.ordinary(), [&bad[..], b"after"].concat());
    for count in [MAX_ERRORS - 1, MAX_ERRORS, 3 * MAX_ERRORS] {
        let mut d = Diagnostics::default();
        d.feed(&vec![b'a'; count]);
        d.feed(Record::new("~".repeat(256)).bytes());
        d.feed(b"!");
        assert!(d.terminal().unwrap().ends_with(&"~".repeat(256)));
        assert_eq!(d.ordinary().len(), MAX_ERRORS);
        assert_eq!(
            d.ordinary()[MAX_ERRORS - 1],
            if count < MAX_ERRORS { b'!' } else { b'a' }
        );
    }
}

#[test]
fn bounded_drain_errors_and_progress() {
    for site in [Drain::Live, Drain::Status, Drain::Eof] {
        let mut d = Diagnostics::default();
        let mut calls = 0;
        d.drain(site, 0, |_, _| {
            calls += 1;
            Err(io::ErrorKind::Interrupted.into())
        })
        .unwrap();
        assert_eq!(calls, 16);
        let mut calls = 0;
        d.drain(site, 0, |buf, _| {
            calls += 1;
            buf[0] = b'a';
            Ok(1)
        })
        .unwrap();
        assert_eq!(calls, if site == Drain::Live { 16 } else { MAX_ERRORS });
        let error = d
            .drain(site, 0, |_, _| Err(io::ErrorKind::BrokenPipe.into()))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        d.drain(site, 0, |_, _| Err(io::ErrorKind::WouldBlock.into()))
            .unwrap();
    }
    // The writer stays open and supplies more than the snapshot. A fixed
    // 64 KiB budget would miss the cause, and an unbounded drain eats the tail.
    let data = [&vec![b'x'; MAX_ERRORS][..], HOST, b"still writing"].concat();
    let mut input = data.as_slice();
    let mut d = Diagnostics::default();
    let mut interrupted = false;
    d.drain(Drain::Status, MAX_ERRORS + HOST.len(), |buf, _| {
        if !std::mem::replace(&mut interrupted, true) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        assert!(!input.is_empty());
        assert!(buf.len() <= 4096);
        let n = buf.len().min(115);
        input.read(&mut buf[..n])
    })
    .unwrap();
    assert_eq!(input, b"still writing");
    assert_eq!(d.terminal(), Some(CAUSE));
    assert_eq!(d.ordinary(), &data[..MAX_ERRORS]);
}

use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Attempts(Arc<Mutex<Vec<Vec<u8>>>>);

impl Attempts {
    fn scanner(&self) -> Diagnostics {
        let attempts = self.clone();
        Diagnostics::new(Reporter::new(Box::new(move |bytes| {
            attempts.0.lock().unwrap().push(bytes.to_vec());
            Ok(())
        })))
    }

    fn take(&self) -> Vec<Vec<u8>> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

#[test]
fn ordinary_publication_cursor_and_bound() {
    let attempts = Attempts::default();
    for split in 0..=HOST.len() {
        let mut d = attempts.scanner();
        d.offer();
        d.feed(b"plain");
        d.feed(&HOST[..split]);
        d.offer();
        d.offer();
        assert_eq!(attempts.take(), [b"plain"]);
        d.feed(&HOST[split..]);
        d.feed(LATER);
        d.feed(b"!!\x1eY");
        d.offer();
        assert_eq!(attempts.take(), [b"!!"]);
        d.retire_with(true, 0, |_| Err(io::ErrorKind::WouldBlock.into()));
        assert_eq!(attempts.take(), [b"\x1eY"]);
        assert_eq!(d.terminal(), Some(CAUSE));
        assert_eq!(d.ordinary(), b"plain!!\x1eY");
    }
    for n in [MAX_ERRORS - 1, MAX_ERRORS, MAX_ERRORS + 1] {
        let mut d = attempts.scanner();
        let expected = vec![b'a'; n.min(MAX_ERRORS)];
        d.feed(&vec![b'a'; n]);
        d.offer();
        assert_eq!(attempts.take(), std::slice::from_ref(&expected));
        d.feed(HOST);
        d.feed(b"!overshoot");
        d.offer();
        d.feed(LATER);
        d.offer();
        assert_eq!(d.terminal(), Some(CAUSE));
        assert_eq!(d.ordinary().len(), MAX_ERRORS);
        assert_eq!(&d.ordinary()[..expected.len()], expected);
        if n < MAX_ERRORS {
            assert_eq!(attempts.take(), [b"!"]);
        } else {
            assert!(attempts.take().is_empty());
        }
    }
}

#[test]
fn reserved_prefix_viability() {
    let attempts = Attempts::default();
    let fixed = &HOST[..HOST.len() - b"overflow\x1f\n".len()];
    let mut cases: Vec<_> = (0..fixed.len())
        .map(|i| (fixed[..i].to_vec(), b'?'))
        .collect();
    for bad in [0x1f, 0xff, 0, b'\n'] {
        cases.push((fixed.to_vec(), bad));
    }
    cases.push(([fixed, &[b'!'; 256]].concat(), b'!'));
    cases.push(([fixed, b"x\x1f"].concat(), b'?'));
    for (prefix, bad) in cases {
        for capped in [false, true] {
            let mut d = attempts.scanner();
            let mut expected = vec![b'.'; if capped { MAX_ERRORS - prefix.len() } else { 3 }];
            d.feed(&expected);
            d.feed(&prefix);
            d.offer();
            assert_eq!(attempts.take(), std::slice::from_ref(&expected));
            d.feed(&[bad]);
            d.offer();
            let mut exposed = prefix.clone();
            if !capped {
                exposed.push(bad);
            }
            expected.extend_from_slice(&exposed);
            if exposed.is_empty() {
                assert!(attempts.take().is_empty());
            } else {
                assert_eq!(attempts.take(), [exposed]);
            }
            d.offer();
            d.feed(HOST);
            d.offer();
            assert!(attempts.take().is_empty());
            assert_eq!(d.terminal(), Some(CAUSE));
            assert_eq!(d.ordinary(), expected);
        }
    }
    for detail in ["x".to_string(), "~".repeat(256)] {
        let record = Record::new(&detail);
        let bytes = record.bytes();
        for split in 0..=bytes.len() {
            for n in [4, MAX_ERRORS - 2] {
                let mut d = attempts.scanner();
                let before = vec![b'.'; n];
                d.feed(&before);
                d.feed(&bytes[..split]);
                d.offer();
                assert_eq!(attempts.take(), [before]);
                d.feed(&bytes[split..]);
                d.feed(LATER);
                d.feed(b"ok");
                d.offer();
                assert_eq!(attempts.take(), [b"ok"]);
                assert_eq!(&d.ordinary()[n..], b"ok");
                assert!(d.terminal().unwrap().ends_with(&detail));
            }
        }
    }
    let mut d = attempts.scanner();
    d.feed(&HOST[..HOST.len() - 1]);
    d.feed(&HOST[..2]);
    d.offer();
    assert_eq!(attempts.take(), [&HOST[..HOST.len() - 1]]);
    d.retire_with(false, 0, |_| Ok(0));
    assert_eq!(attempts.take(), [&HOST[..2]]);
    assert!(d.terminal().is_none());
}

#[test]
fn retirement_read_limits_and_faults() {
    let attempts = Attempts::default();
    for stop in [
        io::ErrorKind::WouldBlock,
        io::ErrorKind::Interrupted,
        io::ErrorKind::BrokenPipe,
    ] {
        let mut d = attempts.scanner();
        let mut bytes = &b"x\x1eY"[..];
        let mut calls = 0;
        d.retire_with(false, 0, |buf| {
            calls += 1;
            if bytes.is_empty() {
                return Err(stop.into());
            }
            bytes.read(&mut buf[..1])
        });
        assert_eq!(
            calls,
            if stop == io::ErrorKind::Interrupted {
                19
            } else {
                4
            }
        );
        assert_eq!(attempts.take(), [b"x"]);
        let mut rest = &HOST[2..];
        d.retire_with(true, 0, |buf| rest.read(buf));
        assert_eq!(d.ordinary(), b"x");
        assert_eq!(d.terminal(), Some(CAUSE));
        assert!(attempts.take().is_empty());
    }
    let mut d = attempts.scanner();
    d.feed(b"live\x1eY");
    d.drain(Drain::Live, 0, |_, _| Ok(0)).unwrap();
    d.offer();
    assert_eq!(attempts.take(), [b"live\x1eY"]);
    d.retire_with(true, 0, |_| panic!("read after stderr EOF"));
    assert!(attempts.take().is_empty());

    for queued in [0, MAX_ERRORS + 123] {
        let mut d = attempts.scanner();
        let mut total = 0;
        d.retire_with(true, queued, |buf| {
            assert!(buf.len() <= 4096);
            total += buf.len();
            buf.fill(b'x');
            Ok(buf.len())
        });
        assert_eq!(total, queued.max(MAX_ERRORS));
        assert_eq!(attempts.take(), [vec![b'x'; MAX_ERRORS]]);
    }
}

#[test]
fn plugin_runners_ordinary_diagnostic_bounds() {
    for length in [MAX_ERRORS, MAX_ERRORS + 1] {
        let mut diagnostics = Diagnostics::new(Reporter::new(Box::new(|_| {
            Err(io::Error::other("sink failed"))
        })));
        diagnostics.raw = true;
        let mut bytes = HOST.to_vec();
        bytes.extend_from_slice(b"\xff\0");
        bytes.resize(length, b'a');
        diagnostics.feed(&bytes[..10]);
        diagnostics.offer();
        let mut remaining = &bytes[10..];
        diagnostics.retire_with(true, length, |buffer| remaining.read(buffer));
        assert_eq!(diagnostics.ordinary(), &bytes[..MAX_ERRORS]);
        assert!(diagnostics.terminal().is_none());
        let retained = diagnostics.retained();
        assert!(retained.contains("\\xff\\x00"));
        assert_eq!(retained.contains("truncated"), length > MAX_ERRORS);
        assert!(diagnostics.finalized);
    }
}
