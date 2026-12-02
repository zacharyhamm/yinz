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
