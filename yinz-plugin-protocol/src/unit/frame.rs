use super::*;
use serde::ser::{Error as _, SerializeSeq, Serializer};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
};

fn with_storage_limit(max_payload_len: usize, max_storage_len: usize) -> FrameCodec {
    FrameCodec {
        max_storage_len,
        ..FrameCodec::new(max_payload_len)
    }
}

fn empty_buffer_with_capacity<const N: usize>() -> Vec<u8> {
    let mut buffer = Vec::from([0; N]);
    buffer.clear();
    buffer
}

#[derive(Debug, PartialEq, Eq)]
struct IoCause(&'static str);

impl fmt::Display for IoCause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl Error for IoCause {}

fn assert_io_source(error: &FrameError, kind: io::ErrorKind, label: &'static str) {
    let source = error.source().unwrap().downcast_ref::<io::Error>().unwrap();
    assert_eq!(source.kind(), kind);
    assert_eq!(
        source.get_ref().unwrap().downcast_ref::<IoCause>(),
        Some(&IoCause(label))
    );
}

#[derive(Default)]
struct Destination {
    output: Vec<u8>,
    events: Vec<DestinationEvent>,
    script: VecDeque<WriteStep>,
    flush_error: Option<io::Error>,
}

#[derive(Debug, PartialEq, Eq)]
enum DestinationEvent {
    Write(usize),
    Flush,
}

enum WriteStep {
    Accept(usize),
    Fail(io::Error),
}

impl Write for Destination {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.events.push(DestinationEvent::Write(bytes.len()));
        let count = match self.script.pop_front() {
            Some(WriteStep::Accept(count)) => count.min(bytes.len()),
            Some(WriteStep::Fail(error)) => return Err(error),
            None => bytes.len(),
        };
        self.output.extend_from_slice(&bytes[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.events.push(DestinationEvent::Flush);
        self.flush_error.take().map_or(Ok(()), Err)
    }
}

impl Destination {
    fn assert_untouched(&self) {
        assert!(self.output.is_empty());
        assert!(self.events.is_empty());
    }
}

struct HeaderOnly<'a> {
    remaining: &'a [u8],
    body_reads: usize,
}

impl<'a> HeaderOnly<'a> {
    fn new(header: &'a [u8; HEADER_LEN]) -> Self {
        Self {
            remaining: header,
            body_reads: 0,
        }
    }

    fn assert_header_only(&self) {
        assert!(self.remaining.is_empty());
        assert_eq!(self.body_reads, 0);
    }
}

impl Read for HeaderOnly<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if self.remaining.is_empty() {
            self.body_reads += 1;
            return Err(io::Error::other("unexpected body read"));
        }
        self.remaining.read(bytes)
    }
}

mod wire {
    use super::*;

    #[test]
    fn compact_json_wire_bytes_and_typed_round_trip() {
        #[derive(Debug, PartialEq, Eq, serde::Deserialize, Serialize)]
        struct Message {
            text: String,
        }

        let message = Message {
            text: "π\n\"".into(),
        };
        let expected = b"\0\0\0\x11{\"text\":\"\xcf\x80\\n\\\"\"}";
        let codec = FrameCodec::new(expected.len() - HEADER_LEN);
        let mut output = Vec::new();
        codec.write_json(&mut output, &message).unwrap();
        assert_eq!(&output, expected);
        assert_eq!(codec.encode_json(&message).unwrap(), output);
        assert_eq!(
            codec.read_json::<Message>(&mut output.as_slice()).unwrap(),
            message
        );
    }

    #[test]
    fn raw_bytes_round_trip_at_cap_and_reject_one_over() {
        let codec = FrameCodec::new(3);
        let literal = [0, 0, 0, 3, 0xff, 0x00, 0x80];
        let mut output = Vec::new();
        codec
            .write_payload(&mut output, &[0xff, 0x00, 0x80])
            .unwrap();
        assert_eq!(output, literal);
        assert_eq!(
            codec.read_payload(&mut literal.as_slice()).unwrap(),
            [0xff, 0x00, 0x80]
        );

        let mut destination = Destination::default();
        assert!(matches!(
            codec.write_payload(&mut destination, &[1, 2, 3, 4]),
            Err(FrameError::PayloadTooLarge { max_payload_len: 3 })
        ));
        destination.assert_untouched();
    }

    #[test]
    fn zero_payload_uses_only_the_header() {
        use DestinationEvent::*;
        let codec = FrameCodec::new(0);
        let mut destination = Destination::default();
        codec.write_payload(&mut destination, &[]).unwrap();
        assert_eq!(destination.output, [0, 0, 0, 0]);
        assert_eq!(destination.events, [Write(4), Flush]);

        let mut input = HeaderOnly::new(&[0, 0, 0, 0]);
        let payload = codec
            .read_payload_with(&mut input, |_, _| panic!("reserved an empty body"))
            .unwrap();
        assert!(payload.is_empty());
        input.assert_header_only();
    }

    #[test]
    fn truncated_input_reports_the_failed_read_stage() {
        let codec = FrameCodec::new(3);
        let header = codec.read_payload(&mut [0, 0, 0].as_slice()).unwrap_err();
        let body = codec
            .read_payload(&mut [0, 0, 0, 3, b'a'].as_slice())
            .unwrap_err();
        assert!(matches!(
            header,
            FrameError::ReadHeader(error) if error.kind() == io::ErrorKind::UnexpectedEof
        ));
        assert!(matches!(
            body,
            FrameError::ReadBody(error) if error.kind() == io::ErrorKind::UnexpectedEof
        ));
    }

    #[test]
    fn reads_retry_interruption_and_keep_distinct_original_causes() {
        struct ShortReader<'a> {
            remaining: &'a [u8],
            interrupt: bool,
            end_error: Option<io::Error>,
        }
        impl Read for ShortReader<'_> {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                if std::mem::take(&mut self.interrupt) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                if self.remaining.is_empty() {
                    return self.end_error.take().map_or(Ok(0), Err);
                }
                self.interrupt = true;
                self.remaining.read(&mut bytes[..1])
            }
        }

        let codec = FrameCodec::new(4);
        let mut input = ShortReader {
            remaining: b"\0\0\0\x04true",
            interrupt: true,
            end_error: None,
        };
        assert!(codec.read_json::<bool>(&mut input).unwrap());
        assert!(input.remaining.is_empty());

        for (remaining, kind, label) in [
            (b"\0".as_slice(), io::ErrorKind::ConnectionReset, "header"),
            (
                b"\0\0\0\x04tr".as_slice(),
                io::ErrorKind::BrokenPipe,
                "body",
            ),
        ] {
            let error = codec
                .read_json::<bool>(&mut ShortReader {
                    remaining,
                    interrupt: false,
                    end_error: Some(io::Error::new(kind, IoCause(label))),
                })
                .unwrap_err();
            match label {
                "header" => assert!(matches!(error, FrameError::ReadHeader(_))),
                _ => assert!(matches!(error, FrameError::ReadBody(_))),
            }
            assert_io_source(&error, kind, label);
        }
    }

    #[test]
    fn invalid_json_preserves_the_decode_error_and_consumes_one_frame() {
        let codec = FrameCodec::new(4);
        for (mut input, bad_payload) in [
            (b"\0\0\0\0\0\0\0\x04true".as_slice(), b"".as_slice()),
            (b"\0\0\0\x01?\0\0\0\x04true".as_slice(), b"?".as_slice()),
        ] {
            let error = codec.read_json::<bool>(&mut input).unwrap_err();
            assert!(matches!(error, FrameError::Decode(_)));
            let source = error
                .source()
                .unwrap()
                .downcast_ref::<serde_json::Error>()
                .unwrap();
            let expected = serde_json::from_slice::<bool>(bad_payload).unwrap_err();
            assert_eq!(source.classify(), expected.classify());
            assert_eq!(
                (source.line(), source.column()),
                (expected.line(), expected.column())
            );
            assert_eq!(source.to_string(), expected.to_string());
            assert!(codec.read_json::<bool>(&mut input).unwrap());
            assert!(input.is_empty());
        }
    }

    #[test]
    fn json_destination_errors_preserve_cause_and_write_flush_order() {
        use DestinationEvent::*;
        let codec = FrameCodec::new(4);
        let mut destination = Destination {
            script: [
                WriteStep::Fail(io::ErrorKind::Interrupted.into()),
                WriteStep::Accept(6),
                WriteStep::Fail(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    IoCause("json write"),
                )),
            ]
            .into(),
            ..Destination::default()
        };
        let error = codec.write_json(&mut destination, &true).unwrap_err();
        assert!(matches!(error, FrameError::Write(_)));
        assert_io_source(&error, io::ErrorKind::BrokenPipe, "json write");
        assert_eq!(destination.output, b"\0\0\0\x04tr");
        assert_eq!(destination.events, [Write(8), Write(8), Write(2)]);

        let mut destination = Destination {
            flush_error: Some(io::Error::new(
                io::ErrorKind::TimedOut,
                IoCause("json flush"),
            )),
            ..Destination::default()
        };
        let error = codec.write_json(&mut destination, &true).unwrap_err();
        assert!(matches!(error, FrameError::Flush(_)));
        assert_io_source(&error, io::ErrorKind::TimedOut, "json flush");
        assert_eq!(destination.output, b"\0\0\0\x04true");
        assert_eq!(destination.events, [Write(8), Flush]);
    }

    #[test]
    fn serializer_error_after_staging_has_its_own_cause_and_no_output() {
        struct FailingValue;
        impl Serialize for FailingValue {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut sequence = serializer.serialize_seq(Some(2))?;
                sequence.serialize_element(&true)?;
                Err(S::Error::custom("serialize sentinel after staging"))
            }
        }

        let mut destination = Destination::default();
        let error = FrameCodec::new(16)
            .write_json(&mut destination, &FailingValue)
            .unwrap_err();
        assert!(matches!(error, FrameError::Serialize(_)));
        let source = error
            .source()
            .unwrap()
            .downcast_ref::<serde_json::Error>()
            .unwrap();
        assert_eq!(source.to_string(), "serialize sentinel after staging");
        destination.assert_untouched();
    }

    #[test]
    fn over_cap_append_freezes_staged_bytes_and_skips_reservation() {
        let calls = Cell::new(0);
        let mut staging =
            FrameWriter::new(FrameCodec::new(6), |buffer: &mut Vec<u8>, additional| {
                calls.set(calls.get() + 1);
                if buffer.is_empty() {
                    *buffer = empty_buffer_with_capacity::<HEADER_LEN>();
                    Ok(())
                } else {
                    buffer.try_reserve_exact(additional)
                }
            })
            .unwrap();
        staging.write_all(b"ab").unwrap();
        assert_eq!(calls.get(), 2);
        let capacity = staging.bytes.capacity();
        assert_eq!(
            staging.write(b"cdefg").unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            staging.write(b"x").unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(matches!(
            staging.failure,
            Some(FrameError::PayloadTooLarge { max_payload_len: 6 })
        ));
        assert_eq!(staging.bytes, b"\0\0\0\0ab");
        assert_eq!(staging.bytes.capacity(), capacity);
        assert_eq!(calls.get(), 2);
    }
}

#[test]
fn incoming_headers_preserve_rejection_categories_before_body_work() {
    for (codec, cap_rejection) in [
        (FrameCodec::new(3), true),
        (with_storage_limit(4, 7), false),
    ] {
        let size = codec.decode_header([0, 0, 0, 3]).unwrap();
        assert_eq!((size.payload_len(), size.frame_len()), (3, 7));

        let over = [0, 0, 0, 4];
        let reserve_calls = Cell::new(0);
        let reserve_error = Vec::<u8>::new().try_reserve_exact(usize::MAX).unwrap_err();
        let mut direct_input = HeaderOnly::new(&over);
        let mut seam_input = HeaderOnly::new(&over);
        for error in [
            codec.decode_header(over).unwrap_err(),
            codec.read_payload(&mut direct_input).unwrap_err(),
            codec
                .read_payload_with(&mut seam_input, |_, _| {
                    reserve_calls.set(reserve_calls.get() + 1);
                    Err(reserve_error)
                })
                .unwrap_err(),
        ] {
            if cap_rejection {
                assert!(matches!(
                    error,
                    FrameError::PayloadTooLarge { max_payload_len: 3 }
                ));
            } else {
                assert!(matches!(error, FrameError::UnrepresentableLength));
            }
        }
        direct_input.assert_header_only();
        seam_input.assert_header_only();
        assert_eq!(reserve_calls.get(), 0);
    }
}

#[test]
fn raw_writer_preserves_destination_errors_and_ordering() {
    use DestinationEvent::*;
    let codec = FrameCodec::new(3);
    let body = [0xff, 0x00, 0x80];
    let literal = [0, 0, 0, 3, 0xff, 0x00, 0x80];
    let mut destination = Destination {
        script: [
            WriteStep::Fail(io::ErrorKind::Interrupted.into()),
            WriteStep::Accept(2),
            WriteStep::Accept(2),
            WriteStep::Accept(1),
        ]
        .into(),
        ..Destination::default()
    };
    codec.write_payload(&mut destination, &body).unwrap();
    assert_eq!(destination.output, literal);
    assert_eq!(
        destination.events,
        [Write(4), Write(4), Write(2), Write(3), Write(2), Flush]
    );

    let mut destination = Destination {
        script: [
            WriteStep::Accept(4),
            WriteStep::Accept(1),
            WriteStep::Fail(io::Error::new(
                io::ErrorKind::BrokenPipe,
                IoCause("raw body"),
            )),
        ]
        .into(),
        ..Destination::default()
    };
    let error = codec.write_payload(&mut destination, &body).unwrap_err();
    assert!(matches!(error, FrameError::Write(_)));
    assert_io_source(&error, io::ErrorKind::BrokenPipe, "raw body");
    assert_eq!(destination.output, literal[..5]);
    assert_eq!(destination.events, [Write(4), Write(3), Write(2)]);

    let mut destination = Destination {
        flush_error: Some(io::Error::new(
            io::ErrorKind::TimedOut,
            IoCause("raw flush"),
        )),
        ..Destination::default()
    };
    let error = codec.write_payload(&mut destination, &body).unwrap_err();
    assert!(matches!(error, FrameError::Flush(_)));
    assert_io_source(&error, io::ErrorKind::TimedOut, "raw flush");
    assert_eq!(destination.output, literal);
    assert_eq!(destination.events, [Write(4), Write(3), Flush]);
}

#[test]
fn logical_size_limits_are_checked_without_allocation() {
    let wide = FrameCodec::new(usize::MAX);
    let wire_max = u64::from(u32::MAX);
    assert!(matches!(
        FrameCodec::new(3).checked_size(4),
        Err(FrameError::PayloadTooLarge { max_payload_len: 3 })
    ));

    if let Ok(wire_plus_one) = usize::try_from(wire_max + 1) {
        assert!(matches!(
            wide.checked_size(wire_plus_one),
            Err(FrameError::UnrepresentableLength)
        ));
    }
    let wire_total = wire_max + HEADER_LEN as u64;
    if wire_total <= isize::MAX as u64 {
        let total = usize::try_from(wire_total).unwrap();
        let size = wide.decode_header([0xff; HEADER_LEN]).unwrap();
        assert_eq!(size.frame_len(), total);
        assert_eq!(size, wide.checked_size(total - HEADER_LEN).unwrap());
    } else {
        let max_total = isize::MAX as usize;
        let size = wide.checked_size(max_total - HEADER_LEN).unwrap();
        assert_eq!(size.frame_len(), max_total);
        assert!(matches!(
            wide.checked_size(max_total - HEADER_LEN + 1),
            Err(FrameError::UnrepresentableLength)
        ));
        assert!(matches!(
            wide.decode_header([0xff; HEADER_LEN]),
            Err(FrameError::UnrepresentableLength)
        ));
    }

    let narrow = with_storage_limit(usize::MAX, 2_147_483_647);
    assert_eq!(
        narrow.checked_size(2_147_483_643).unwrap().frame_len(),
        2_147_483_647
    );
    assert!(matches!(
        narrow.checked_size(2_147_483_644),
        Err(FrameError::UnrepresentableLength)
    ));
    assert!(matches!(
        checked_frame_len(usize::MAX, usize::MAX),
        Err(FrameError::UnrepresentableLength)
    ));
}

#[test]
fn encoder_capacity_growth_stays_representable() {
    let capacity = 1_073_741_824;
    let len = capacity - 1;
    let ceiling = 2_147_483_647;
    let additional = growth_additional(len, capacity, 1_073_741_830, ceiling).unwrap();
    assert_eq!(additional, 1_073_741_824);
    assert_eq!(len + additional, ceiling);

    let small = FrameCodec::new(3).max_frame_len().unwrap();
    assert_eq!(small, 7);
    assert_eq!(growth_additional(4, 4, 5, small).unwrap(), 3);
    assert_eq!(growth_additional(4, 4, 5, 12).unwrap(), 4);
    assert_eq!(growth_additional(4, 7, 7, small).unwrap(), 0);
    assert!(matches!(
        growth_additional(7, 8, 8, small),
        Err(FrameError::UnrepresentableLength)
    ));
}

#[test]
fn size_rejections_stop_serde_traversal() {
    struct Sequence<'a>(&'a Cell<usize>);
    impl Serialize for Sequence<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.collect_seq(["ab", "later", "last"].into_iter().inspect(|_| {
                self.0.set(self.0.get() + 1);
            }))
        }
    }

    #[derive(Clone, Copy)]
    enum Recovery {
        Retry,
        Replace,
        FinishEmpty,
    }

    struct CatchesSizeError {
        recovery: Recovery,
        caught: Cell<bool>,
        rejected_retry: Cell<bool>,
        finished: Cell<bool>,
    }
    impl Serialize for CatchesSizeError {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let count = match self.recovery {
                Recovery::FinishEmpty => 0,
                _ => 2,
            };
            let mut sequence = serializer.serialize_seq(Some(count))?;
            self.caught.set(sequence.serialize_element("ab").is_err());
            match self.recovery {
                Recovery::Retry => {
                    self.rejected_retry
                        .set(sequence.serialize_element("x").is_err());
                },
                Recovery::Replace => {
                    return Err(S::Error::custom("replacement serialization error"))
                },
                Recovery::FinishEmpty => {},
            }
            let result = sequence.end();
            self.finished.set(result.is_ok());
            result
        }
    }

    let requests = RefCell::new(Vec::new());
    let frame = FrameCodec::new(3)
        .encode_json_with("a", |buffer, additional| {
            requests.borrow_mut().push((buffer.len(), additional));
            if buffer.is_empty() {
                *buffer = empty_buffer_with_capacity::<HEADER_LEN>();
                Ok(())
            } else {
                buffer.try_reserve_exact(additional)
            }
        })
        .unwrap();
    assert_eq!(frame, [0, 0, 0, 3, 34, 97, 34]);
    assert_eq!(*requests.borrow(), [(0, 4), (4, 3)]);

    let mut destination = Destination::default();
    assert!(matches!(
        FrameCodec::new(2).write_json(&mut destination, "a"),
        Err(FrameError::PayloadTooLarge { max_payload_len: 2 })
    ));
    destination.assert_untouched();

    let zero = FrameCodec::new(0);
    let mut bytes = Vec::new();
    zero.write_payload(&mut bytes, &[]).unwrap();
    assert_eq!(bytes, [0, 0, 0, 0]);
    assert!(zero.read_payload(&mut bytes.as_slice()).unwrap().is_empty());

    for capped in [true, false] {
        let codec = |limit| {
            if capped {
                FrameCodec::new(limit)
            } else {
                with_storage_limit(usize::MAX, limit + HEADER_LEN)
            }
        };
        let assert_rejection = |error, limit| {
            if capped {
                assert!(
                    matches!(error, FrameError::PayloadTooLarge { max_payload_len } if max_payload_len == limit)
                );
            } else {
                assert!(matches!(error, FrameError::UnrepresentableLength));
            }
        };
        let pulls = Cell::new(0);
        let error = codec(3)
            .write_json(&mut destination, &Sequence(&pulls))
            .unwrap_err();
        assert_rejection(error, 3);
        assert_eq!(pulls.get(), 1);
        destination.assert_untouched();

        for (recovery, limit) in [
            (Recovery::Retry, 3),
            (Recovery::Replace, 3),
            (Recovery::FinishEmpty, 2),
        ] {
            let value = CatchesSizeError {
                recovery,
                caught: Cell::new(false),
                rejected_retry: Cell::new(false),
                finished: Cell::new(false),
            };
            let error = codec(limit)
                .write_json(&mut destination, &value)
                .unwrap_err();
            assert_rejection(error, limit);
            assert!(value.caught.get());
            assert_eq!(
                value.rejected_retry.get(),
                matches!(recovery, Recovery::Retry)
            );
            assert_eq!(
                value.finished.get(),
                matches!(recovery, Recovery::FinishEmpty)
            );
            destination.assert_untouched();
        }
    }
}

#[test]
fn reservation_failures_keep_their_stage_and_cause() {
    struct CountedValue<'a>(&'a Cell<usize>);
    impl Serialize for CountedValue<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            self.0.set(self.0.get() + 1);
            serializer.serialize_bool(true)
        }
    }

    struct ObservesDiscard {
        replace_result: bool,
        acknowledged: Cell<bool>,
        finished: Cell<bool>,
    }
    impl Serialize for ObservesDiscard {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut sequence = serializer.serialize_seq(Some(1))?;
            sequence.serialize_element("ab")?;
            self.acknowledged.set(true);
            if self.replace_result {
                return Err(S::Error::custom("serializer failed after discarded write"));
            }
            let result = sequence.end();
            self.finished.set(result.is_ok());
            result
        }
    }

    let injected = Vec::<u8>::new().try_reserve_exact(usize::MAX).unwrap_err();
    let assert_reserve_source = |error: &FrameError| {
        assert_eq!(
            error.source().unwrap().downcast_ref::<TryReserveError>(),
            Some(&injected)
        );
    };

    let codec = FrameCodec::new(6);
    let read_requests = RefCell::new(Vec::new());
    let mut input = HeaderOnly::new(&[0, 0, 0, 3]);
    let error = codec
        .read_payload_with(&mut input, |buffer, additional| {
            read_requests.borrow_mut().push((buffer.len(), additional));
            Err(injected.clone())
        })
        .unwrap_err();
    assert!(matches!(error, FrameError::ReadReserve(_)));
    assert_reserve_source(&error);
    assert_eq!(*read_requests.borrow(), [(0, 3)]);
    input.assert_header_only();

    let prefix_requests = RefCell::new(Vec::new());
    let serialize_calls = Cell::new(0);
    let mut destination = Destination::default();
    let error = codec
        .write_json_with(
            &mut destination,
            &CountedValue(&serialize_calls),
            |buffer, additional| {
                prefix_requests
                    .borrow_mut()
                    .push((buffer.len(), additional));
                Err(injected.clone())
            },
        )
        .unwrap_err();
    assert!(matches!(error, FrameError::EncodeReserve(_)));
    assert_reserve_source(&error);
    assert_eq!(serialize_calls.get(), 0);
    assert_eq!(*prefix_requests.borrow(), [(0, 4)]);
    destination.assert_untouched();

    let requests = RefCell::new(Vec::new());
    let reserve = |buffer: &mut Vec<u8>, additional| {
        requests.borrow_mut().push((buffer.len(), additional));
        if buffer.is_empty() {
            // Leave room for the array opener and opening quote before growth is needed.
            *buffer = empty_buffer_with_capacity::<6>();
            Ok(())
        } else {
            Err(injected.clone())
        }
    };
    let value = ["ab"];
    let error = codec
        .write_json_with(&mut destination, &value, reserve)
        .unwrap_err();
    assert!(matches!(error, FrameError::EncodeReserve(_)));
    assert_reserve_source(&error);
    assert_eq!(*requests.borrow(), [(0, 4), (6, 4)]);
    destination.assert_untouched();

    for replace_result in [false, true] {
        requests.borrow_mut().clear();
        let value = ObservesDiscard {
            replace_result,
            acknowledged: Cell::new(false),
            finished: Cell::new(false),
        };
        let error = codec
            .write_json_with(&mut destination, &value, reserve)
            .unwrap_err();
        assert!(matches!(error, FrameError::EncodeReserve(_)));
        assert_reserve_source(&error);
        assert!(value.acknowledged.get());
        assert_eq!(value.finished.get(), !replace_result);
        assert_eq!(*requests.borrow(), [(0, 4), (6, 4)]);
        destination.assert_untouched();
    }

    requests.borrow_mut().clear();
    let mut staging = FrameWriter::new(codec, reserve).unwrap();
    assert_eq!(staging.bytes, [0; HEADER_LEN]);
    staging.write_all(b"[\"").unwrap();
    let original = staging.bytes.clone();
    let capacity = staging.bytes.capacity();
    assert_eq!(staging.write(b"ab").unwrap(), 2);
    assert_eq!(staging.bytes, original);
    assert_eq!(staging.bytes.capacity(), capacity);
    assert_reserve_source(staging.failure.as_ref().unwrap());

    assert_eq!(staging.write(b"over cap").unwrap(), 8);
    staging.flush().unwrap();
    assert_eq!(staging.bytes, original);
    assert_eq!(staging.bytes.capacity(), capacity);
    let error = staging.failure.unwrap();
    assert!(matches!(error, FrameError::EncodeReserve(_)));
    assert_reserve_source(&error);
    assert_eq!(*requests.borrow(), [(0, 4), (6, 4)]);
}
