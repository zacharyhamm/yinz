use super::*;
use std::sync::{Arc, Mutex};

#[test]
fn stderr_preserves_partial_lines_and_reports_each_byte_once_through_retirement() {
    let output = Arc::new(Mutex::new(Vec::new()));
    let sink = output.clone();
    let mut diagnostics = Diagnostics::new(Reporter::new(Box::new(move |bytes| {
        sink.lock().unwrap().extend_from_slice(bytes);
        Ok(())
    })));
    diagnostics.feed(b"first\n\xc3");
    diagnostics.offer_lines();
    assert_eq!(*output.lock().unwrap(), b"first\n");
    diagnostics.feed(b"\xa9\npartial");
    diagnostics.offer_lines();
    assert_eq!(*output.lock().unwrap(), "first\né\n".as_bytes());
    diagnostics.retire_with(false, 0, |_| Err(io::ErrorKind::WouldBlock.into()));
    let mut late = &b" tail"[..];
    diagnostics.retire_with(true, 0, |buffer| io::Read::read(&mut late, buffer));
    assert_eq!(*output.lock().unwrap(), "first\né\npartial tail".as_bytes());
}

#[test]
fn stderr_drains_excess_without_growing_the_capture() {
    let bytes = vec![b'x'; MAX_ERRORS + 4096];
    let mut input = bytes.as_slice();
    let mut diagnostics = Diagnostics::default();
    diagnostics.retire_with(true, input.len(), |buffer| {
        io::Read::read(&mut input, buffer)
    });
    assert!(input.is_empty());
    assert_eq!(diagnostics.ordinary.len(), MAX_ERRORS);
    assert!(diagnostics.retained().ends_with("(truncated)"));
}
