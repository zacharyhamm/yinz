use super::*;
use std::io::Read;

const HOST: &[u8] =
    b"\x1eYINZ-STEEL/1 CallbackRequest HostCall EncodeReserve TryReserveError overflow\x1f\n";
const RESOLVER: &[u8] =
    b"\x1eYINZ-STEEL/1 CallbackRequest ResolverRequest EncodeReserve TryReserveError later\x1f\n";
const CAUSE: &str = "Steel worker CallbackRequest HostCall: serialize Steel worker frame: reserve frame encoding buffer (EncodeReserve): TryReserveError: overflow";

#[test]
fn terminal_record_stream_and_bounds() {
    assert_eq!(Record::new(Callback::Host, "overflow").bytes(), HOST);
    assert_eq!(Record::new(Callback::Resolver, "later").bytes(), RESOLVER);
    for invalid in ["", "bad\n", "é", &"x".repeat(257)] {
        assert_eq!(Record::new(Callback::Source, invalid).bytes(),
            b"\x1eYINZ-STEEL/1 CallbackRequest SourceRequest EncodeReserve TryReserveError detail unavailable\x1f\n");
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
    for b in [&bad[..], HOST, RESOLVER, b"after", HOST].concat() {
        d.feed(&[b]);
    }
    assert_eq!(d.terminal(), Some(CAUSE));
    assert_eq!(d.ordinary(), [&bad[..], b"after"].concat());
    for count in [MAX_ERRORS - 1, MAX_ERRORS, 3 * MAX_ERRORS] {
        let mut d = Diagnostics::default();
        d.feed(&vec![b'a'; count]);
        d.feed(Record::new(Callback::Resolver, "~".repeat(256)).bytes());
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
