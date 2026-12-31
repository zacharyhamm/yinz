use super::*;

#[test]
fn every_split_of_common_sequences_refuses_an_incomplete_snapshot() {
    for sequence in [
        b"\x1b[31m".as_slice(),
        b"\x1b]2;title\x07",
        b"\x1bPdata\x1b\\",
        b"\x1bPz\x9c",
        b"\x1b(0",
        "🙂".as_bytes(),
    ] {
        for split in 1..sequence.len() {
            let mut boundary = ParserBoundary::default();
            boundary.advance(&sequence[..split]);
            assert!(!boundary.is_ground(), "{sequence:?} at {split}");
            boundary.advance(&sequence[split..]);
            assert!(boundary.is_ground(), "{sequence:?} at {split}");
        }
    }
}

#[test]
fn scanning_a_batch_keeps_the_same_boundary_and_owner_as_single_bytes() {
    let bytes = b"\x1b]title\x1b\\\x1b[38;2;10;20;30m\xe2\x94\x80\xf0\x1b[?996";
    check_splits(&ParserBoundary::default(), bytes);
}

#[test]
fn osc_overflow_ignores_embedded_escapes_until_bel_or_st_across_splits() {
    let mut bytes = b"\x1b]".to_vec();
    bytes.resize(2 + vte::MAX_OSC_BYTES, b'x');
    let mut full = ParserBoundary::default();
    full.advance(&bytes);
    for tail in [b";\x1b[0m\x07\x1b]10;?".as_slice(), b";\x1b[0m\x1b\\\x1b[6"] {
        check_splits(&full, tail);
    }

    bytes.extend_from_slice(b";\x1b[0m");
    let mut batch = ParserBoundary::default();
    batch.advance(&bytes);
    assert!(!batch.is_ground());
    batch.advance(b"\x07");
    assert!(batch.is_ground());
}

fn check_splits(initial: &ParserBoundary, bytes: &[u8]) {
    for split in 0..=bytes.len() {
        let mut batch = initial.clone();
        let mut single = initial.clone();
        for chunk in [&bytes[..split], &bytes[split..]] {
            batch.paused_launch = Some("owner".into());
            single.paused_launch = Some("owner".into());
            batch.advance(chunk);
            for byte in chunk {
                single.advance(std::slice::from_ref(byte));
            }
            assert_eq!(
                serde_json::to_value((batch.osc_limit, &batch)).unwrap(),
                serde_json::to_value((single.osc_limit, &single)).unwrap(),
                "split at {split}"
            );
        }
    }
}

#[test]
fn cancellation_and_invalid_utf8_do_not_hide_following_escape_sequences() {
    let mut boundary = ParserBoundary::default();
    boundary.advance(b"\x1b[12\x18");
    assert!(boundary.is_ground());
    boundary.advance(b"\xf0\x1b[32");
    assert!(!boundary.is_ground());
    boundary.advance(b"mtext");
    assert!(boundary.is_ground());
    boundary.advance(b"\x1b]payload\x1b");
    assert!(!boundary.is_ground());
    boundary.advance(b"\\");
    assert!(boundary.is_ground());
}

#[test]
fn vte_can_stop_at_each_parameter_byte_without_changing_the_continuation() {
    use std::cell::Cell;

    struct StopAfter(Cell<usize>);
    impl vte::Perform for StopAfter {
        fn terminated(&self) -> bool {
            let left = self.0.get();
            self.0.set(left.saturating_sub(1));
            left == 0
        }
    }

    let bytes = b"\x1b[38;2;12;130;254m\x1b[4:3m\x1b[?996n";
    for end in 0..=bytes.len() {
        let mut parser = vte::Parser::new();
        let mut stop = StopAfter(Cell::new(end));
        assert_eq!(parser.advance_until_terminated(&mut stop, bytes), end);
        let mut expected = vte::Parser::new();
        expected.advance(&mut stop, &bytes[..end]);
        assert_eq!(
            serde_json::to_value(parser).unwrap(),
            serde_json::to_value(expected).unwrap(),
            "stopped after {end} bytes"
        );
    }
}

#[test]
fn dcs_eight_bit_terminator_matches_vte_at_every_split() {
    #[derive(Default)]
    struct Printed(String);
    impl vte::Perform for Printed {
        fn print(&mut self, character: char) {
            self.0.push(character);
        }
    }
    let bytes = b"\x1bPz\x9cOK";
    for split in 0..=bytes.len() {
        let mut parser = vte::Parser::new();
        let mut printed = Printed::default();
        let mut boundary = ParserBoundary::default();
        for chunk in [&bytes[..split], &bytes[split..]] {
            parser.advance(&mut printed, chunk);
            boundary.advance(chunk);
        }
        assert_eq!(printed.0, "OK");
        assert!(boundary.is_ground());
    }
    // vte only accepts ST in DCS passthrough, not in an unfinished or invalid header.
    for bytes in [
        b"\x1bP\x9c".as_slice(),
        b"\x1bP1\x9c",
        b"\x1bP 1z\x9c",
        b"\x1b]title\x9c",
        b"\x1b_hidden\x9c",
    ] {
        let mut boundary = ParserBoundary::default();
        boundary.advance(bytes);
        assert!(!boundary.is_ground(), "{bytes:?}");
    }
}
