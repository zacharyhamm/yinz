use yinz_plugin_protocol::frame::{FrameCodec, FrameError, HEADER_LEN};

// This test binary never inspects either registry before this test. The protocol
// unit tests deliberately inspect both, so they cannot check lazy initialization.
#[cfg(feature = "test-support")]
#[test]
fn postcard_dispatch_only_expands_the_registry_on_inspection() {
    use std::sync::LazyLock;
    use yinz_plugin_protocol::{
        postcard::{Codec, Handshake, CAPABILITY, MESSAGES, MESSAGE_CAPABILITY, REGISTRY},
        v1::{self, HostMessage, Operation},
    };
    use yinz_types::data::Event;

    let [families, messages] = [false, true].map(|individual| {
        let mut ready = v1::Ready::fixture();
        ready.capabilities.push(CAPABILITY.into());
        if individual {
            ready.capabilities.push(MESSAGE_CAPABILITY.into());
        }
        let host = Handshake::after_ready(&ready).unwrap();
        let (response, runner) = host.respond(&host.offer().unwrap()).unwrap();
        let codec = Codec::Postcard(host.accept(&response).unwrap().unwrap());
        let update = HostMessage::Call(v1::Call {
            exchange_id: 3,
            generation: 1,
            actor: Some(v1::Actor {
                id: 1,
                generation: None,
            }),
            entry: v1::Entry::Enter,
            group: v1::Group::Start,
            operation: Operation::ParentUpdate {
                event: Box::new(Event::InputReceived),
            },
        });
        let frame = codec.encode_host(&update).unwrap();
        assert_eq!(codec.decode_host(&frame[HEADER_LEN..]).unwrap(), update);
        runner.unwrap()
    });
    assert!(LazyLock::get(&REGISTRY).is_none());
    assert!(LazyLock::get(&MESSAGES).is_none());

    assert!(families
        .entries()
        .any(|e| e.id == 6 && !e.layout.is_empty()));
    assert!(LazyLock::get(&MESSAGES).is_none());
    assert!(messages
        .entries()
        .any(|e| e.name == "Update.InputReceived" && !e.layout.is_empty()));
}

#[test]
fn public_frame_codec_round_trips() {
    let codec = FrameCodec::new(3);
    let header: [u8; HEADER_LEN] = [0, 0, 0, 3];
    let size = codec.checked_size(3).unwrap();
    assert_eq!((size.payload_len(), size.frame_len()), (3, 7));
    assert_eq!(codec.decode_header(header).unwrap(), size);

    let over_cap = [0, 0, 0, 4];
    for error in [
        codec.checked_size(4).unwrap_err(),
        codec.decode_header(over_cap).unwrap_err(),
        codec.read_payload(&mut over_cap.as_slice()).unwrap_err(),
    ] {
        assert!(matches!(
            error,
            FrameError::PayloadTooLarge { max_payload_len: 3 }
        ));
    }
    let wide = FrameCodec::new(usize::MAX);
    let unrepresentable =
        usize::try_from(u64::from(u32::MAX) + 1).unwrap_or(isize::MAX as usize - HEADER_LEN + 1);
    assert!(matches!(
        wide.checked_size(unrepresentable),
        Err(FrameError::UnrepresentableLength)
    ));

    let literal_json = [0, 0, 0, 3, b'"', b'a', b'"'];
    assert_eq!(codec.encode_json("a").unwrap(), literal_json);
    let mut output = Vec::new();
    codec.write_json(&mut output, "a").unwrap();
    assert_eq!(output, literal_json);
    assert_eq!(
        codec.read_json::<String>(&mut output.as_slice()).unwrap(),
        "a"
    );

    let literal_raw = [0, 0, 0, 3, 0xff, 0x00, 0x80];
    output.clear();
    codec
        .write_payload(&mut output, &[0xff, 0x00, 0x80])
        .unwrap();
    assert_eq!(output, literal_raw);
    assert_eq!(
        codec.read_payload(&mut literal_raw.as_slice()).unwrap(),
        [0xff, 0x00, 0x80]
    );
}

#[cfg(feature = "test-support")]
#[test]
fn public_frame_test_support_preserves_reservation_error() {
    use std::{collections::TryReserveError, error::Error};
    let mut input = &b"\0\0\0\x03[1]"[..];
    let error = FrameCodec::new(3)
        .read_json_with_reserve::<Vec<u8>>(&mut input, |buf, len| {
            assert_eq!(len, 3);
            buf.try_reserve_exact(usize::MAX)
        })
        .unwrap_err();
    assert!(matches!(error, FrameError::ReadReserve(_)));
    assert!(error.source().unwrap().is::<TryReserveError>());
    assert_eq!(input, b"[1]");
}
