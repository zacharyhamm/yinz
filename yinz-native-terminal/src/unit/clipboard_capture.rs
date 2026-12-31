use super::*;
use std::{io::Write, os::unix::net::UnixStream};

#[test]
fn native_resume_clipboard_reader_bounds_partial_and_completed_offers() {
    let (reader, mut offer) = UnixStream::pair().unwrap();
    offer.write_all(b"0123456789").unwrap();
    assert!(matches!(
        read_pipe(reader, Instant::now() + Duration::from_secs(1), 8).unwrap(),
        ClipboardText::TooLarge
    ));
    let (reader, mut offer) = UnixStream::pair().unwrap();
    offer.write_all(b"01234567").unwrap();
    drop(offer);
    assert!(matches!(
        read_pipe(reader, Instant::now() + Duration::from_secs(1), 8).unwrap(),
        ClipboardText::Text(text) if text == "01234567"
    ));
    let (reader, mut stalled) = UnixStream::pair().unwrap();
    stalled.write_all(b"partial").unwrap();
    let deadline = Instant::now() + Duration::from_millis(100);
    assert!(read_pipe(reader, deadline, 8).is_err());
    assert!(Instant::now() >= deadline);
    drop(stalled);
}

fn property_reply(type_: Atom, format: u8, bytes: &[u8]) -> xproto::GetPropertyReply {
    xproto::GetPropertyReply {
        type_,
        format,
        sequence: 1,
        length: bytes.len().div_ceil(4) as u32,
        bytes_after: 0,
        value_len: (bytes.len() * 8 / usize::from(format)) as u32,
        value: bytes.to_vec(),
    }
}

#[test]
fn native_capture_x11_text_uses_returned_type_for_immediate_and_incremental_text() {
    let latin = u32::from(AtomEnum::STRING);
    let utf8 = [88];
    for incremental in [false, true] {
        let mut transfer = PropertyText::default();
        let mut result = transfer.accept(property_reply(latin, 8, &[0xe9]), &utf8, !incremental);
        if incremental {
            assert!(result.is_none());
            result = transfer.accept(property_reply(latin, 8, &[]), &utf8, true);
        }
        assert!(matches!(result, Some(ClipboardText::Text(text)) if text == "é"));
    }
    for (type_, format, data) in [
        (99, 8, &b"x"[..]),
        (88, 16, &b"x"[..]),
        (88, 8, &[0xff][..]),
    ] {
        assert!(matches!(
            PropertyText::default().accept(property_reply(type_, format, data), &utf8, true),
            Some(ClipboardText::Indeterminate)
        ));
    }
    let mut mixed = PropertyText::default();
    assert!(mixed
        .accept(property_reply(latin, 8, b"a"), &utf8, false)
        .is_none());
    assert!(matches!(
        mixed.accept(property_reply(88, 8, b"b"), &utf8, false),
        Some(ClipboardText::Indeterminate)
    ));
}

#[test]
fn native_capture_x11_incr_enforces_announced_raw_byte_minimum() {
    let incr = 90;
    let latin = u32::from(AtomEnum::STRING);
    for minimum in [4_u32, 3, 2] {
        let mut transfer = PropertyText::default();
        let header = property_reply(incr, 32, &minimum.to_ne_bytes());
        assert!(transfer.start(header, incr, &[]).is_none());
        for chunk in [&b"ab"[..], &[0xe9]] {
            assert!(transfer
                .accept(property_reply(latin, 8, chunk), &[], false)
                .is_none());
        }
        let result = transfer.accept(property_reply(latin, 8, &[]), &[], true);
        if minimum > 3 {
            assert!(matches!(result, Some(ClipboardText::Indeterminate)));
        } else {
            assert!(matches!(result, Some(ClipboardText::Text(text)) if text == "abé"));
        }
    }
}

#[test]
fn native_capture_wayland_abstains_with_two_seats() {
    assert_eq!(unique_seat(["seat-a", "seat-b"].into_iter()), None);
    assert_eq!(unique_seat(["seat-b"].into_iter()), Some("seat-b"));
}

#[test]
fn native_capture_wayland_text_respects_the_offer_encoding() {
    let offer = |mime, bytes: &[u8]| {
        let (reader, mut writer) = UnixStream::pair().unwrap();
        writer.write_all(bytes).unwrap();
        drop(writer);
        wayland_text(reader, mime, false, Instant::now() + Duration::from_secs(1))
    };
    for mime in [
        "text/plain",
        "UTF8_STRING",
        "text/plain; Charset=\"UTF-8\"",
        "text/html;charset=utf-8",
        "text/plain;format=flowed;charset=utf-8",
    ] {
        assert!(matches!(offer(mime, "é".as_bytes()), ClipboardText::Text(text) if text == "é"));
    }
    for mime in [
        "text/plain;charset=utf-16le",
        "STRING",
        "text/plain;charset=utf-8;charset=utf-16le",
    ] {
        assert!(matches!(offer(mime, b"A\0"), ClipboardText::Indeterminate));
    }
    assert!(matches!(
        offer("UTF8_STRING", &[0xff]),
        ClipboardText::Indeterminate
    ));
}

#[test]
fn native_paste_wayland_fallback_still_requires_utf8_text() {
    let offers = [
        "image/png",
        "text/uri-list;charset=utf-16le",
        "text/uri-list",
    ]
    .map(String::from);
    assert_eq!(wayland_text_offer(&offers, false), None);
    assert_eq!(wayland_text_offer(&offers, true), Some("text/uri-list"));
    let (reader, mut writer) = UnixStream::pair().unwrap();
    writer.write_all(&[0xff]).unwrap();
    drop(writer);
    assert!(matches!(
        wayland_text(
            reader,
            "text/uri-list",
            true,
            Instant::now() + Duration::from_secs(1)
        ),
        ClipboardText::Indeterminate
    ));
}

#[test]
fn native_capture_wayland_selects_a_decodable_alternative() {
    let select = |offers: &[&str]| {
        let offers = offers
            .iter()
            .map(|mime| (*mime).to_owned())
            .collect::<Vec<_>>();
        wayland_text_offer(&offers, false).map(str::to_owned)
    };
    for offers in [
        ["STRING", "text/plain"],
        ["text/plain", "STRING"],
        ["text/plain;charset=utf-16le", "text/plain"],
    ] {
        assert_eq!(select(&offers).as_deref(), Some("text/plain"));
    }
    assert_eq!(select(&["STRING", "text/plain;charset=utf-16le"]), None);
    assert_eq!(
        select(&[
            "text/html;charset=utf-8",
            "UTF8_STRING",
            "text/plain;charset=utf-8"
        ])
        .as_deref(),
        Some("text/plain;charset=utf-8")
    );
}

#[test]
fn native_capture_wayland_reads_text_after_offer_replacement() {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut offers = [
        vec!["UTF8_STRING".into(), "text/plain".into()],
        vec!["STRING".into(), "text/plain".into()],
    ]
    .into_iter();
    let mut requests = Vec::new();
    let text = read_wayland_offer(
        false,
        deadline,
        || Ok(offers.next().expect("unexpected offer lookup")),
        |requested| {
            requests.push(requested.to_owned());
            // The owner changed after discovery. Both owners offer the same plain text.
            let mime = wl_clipboard_rs::paste::select_mime_type(
                vec!["STRING".into(), "text/plain".into()],
                MimeType::Specific(requested),
            )
            .ok_or(WaylandError::NoMimeType)?;
            let (reader, mut writer) = UnixStream::pair().unwrap();
            writer.write_all("café".as_bytes()).unwrap();
            drop(writer);
            Ok(wayland_text(reader, &mime, false, deadline))
        },
    )
    .unwrap();
    assert_eq!(requests, ["UTF8_STRING", "text/plain"]);
    assert!(matches!(text, ClipboardText::Text(value) if value == "café"));
}

#[test]
fn native_capture_x11_falls_back_only_after_a_complete_unsupported_conversion() {
    let incr = 90;
    let utf8 = [88];
    let start = |reply| PropertyText::default().start(reply, incr, &utf8);
    // A complete, deleted, non-INCR property of the wrong type or encoding.
    for (type_, format, data) in [
        (99, 8, &b"x"[..]),
        (88, 16, &b"xx"[..]),
        (88, 8, &[0xff][..]),
    ] {
        assert!(matches!(
            start(property_reply(type_, format, data)),
            Some(Conversion::Unsupported)
        ));
    }
    // More bytes remain, so the owner has not finished with the property.
    let mut partial = property_reply(99, 8, b"x");
    partial.bytes_after = 4;
    assert!(matches!(
        start(partial),
        Some(Conversion::Done(ClipboardText::Indeterminate))
    ));
    assert!(matches!(
        start(property_reply(88, 8, b"ok")),
        Some(Conversion::Done(ClipboardText::Text(text))) if text == "ok"
    ));
    // After INCR began, a type change ends the conversion instead of falling back.
    let mut transfer = PropertyText::default();
    assert!(transfer
        .start(property_reply(incr, 32, &4_u32.to_ne_bytes()), incr, &utf8)
        .is_none());
    assert!(transfer
        .accept(property_reply(88, 8, b"ab"), &utf8, false)
        .is_none());
    assert!(matches!(
        transfer.accept(property_reply(99, 8, b"cd"), &utf8, false),
        Some(ClipboardText::Indeterminate)
    ));

    let outcomes = |list: Vec<Conversion>| {
        let mut list = list.into_iter();
        let mut tried = Vec::new();
        let text = read_targets(1..=6, |target| {
            tried.push(target);
            Ok(list.next().expect("unexpected target request"))
        })
        .unwrap();
        (text, tried)
    };
    let (text, tried) = outcomes(vec![
        Conversion::Refused,
        Conversion::Unsupported,
        Conversion::Done(ClipboardText::Text("third".into())),
    ]);
    assert!(matches!(text, ClipboardText::Text(text) if text == "third"));
    assert_eq!(tried, [1, 2, 3]);
    let (text, tried) = outcomes(vec![Conversion::Done(ClipboardText::Indeterminate)]);
    assert!(matches!(text, ClipboardText::Indeterminate));
    assert_eq!(tried, [1]);
}
