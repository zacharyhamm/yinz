use super::*;

#[test]
fn native_resume_capture_macos_bounds_utf8_without_truncating_text() {
    autoreleasepool(|_| {
        let text = "é\0界";
        let source = NSString::from_str(text);
        assert!(matches!(
            bounded_utf8(&source, text.len()),
            ClipboardText::Text(restored) if restored == text
        ));
        assert!(matches!(
            bounded_utf8(&source, text.len() - 1),
            ClipboardText::TooLarge
        ));
        assert!(matches!(
            bounded_utf8(&NSString::from_str(""), 0),
            ClipboardText::Text(restored) if restored.is_empty()
        ));
        assert!(matches!(
            bounded_utf8(&NSString::from_str("abc"), 2),
            ClipboardText::TooLarge
        ));
    });
}

/// Half of a surrogate pair is valid in an NSString, but not in UTF-8.
#[test]
fn native_resume_capture_macos_reports_text_that_utf8_cannot_represent() {
    use objc2_foundation::NSRange;
    autoreleasepool(|_| {
        for (text, half) in [("😀", 0), ("😀", 1), ("a😀", 0), ("界😀", 0)] {
            let source = NSString::from_str(text);
            let end = source.len_utf16() - 1;
            let broken = source.substringWithRange(NSRange::new(half, end.max(1)));
            assert!(
                matches!(bounded_utf8(&broken, 64), ClipboardText::Indeterminate),
                "{text:?} {half}: {} bytes",
                broken.len()
            );
        }
    });
}

#[test]
#[expect(unsafe_code, reason = "objc2 leaves every foreign constant unsafe")]
fn native_capture_macos_reads_an_isolated_pasteboard() {
    use objc2_app_kit::{NSPasteboardTypePNG, NSPasteboardTypeString};
    autoreleasepool(|_| {
        let pasteboard = NSPasteboard::pasteboardWithUniqueName();
        pasteboard.clearContents();
        assert!(matches!(read_text(&pasteboard), ClipboardText::Absent));
        let write = |text: &str, pasteboard_type| {
            pasteboard.clearContents();
            assert!(pasteboard.setString_forType(&NSString::from_str(text), pasteboard_type));
        };
        // SAFETY: AppKit provides these constant pasteboard types for the lifetime of the process.
        let (string, png) = unsafe { (NSPasteboardTypeString, NSPasteboardTypePNG) };
        assert_eq!(text_type(), string);
        write("pasteboard é", string);
        assert!(
            matches!(read_text(&pasteboard), ClipboardText::Text(text) if text == "pasteboard é")
        );
        write("", string);
        assert!(matches!(read_text(&pasteboard), ClipboardText::Text(text) if text.is_empty()));
        write("not text", png);
        assert!(matches!(
            read_text(&pasteboard),
            ClipboardText::Indeterminate
        ));
        write(&"x".repeat(MAX_RESUME_BYTES + 1), string);
        assert!(matches!(read_text(&pasteboard), ClipboardText::TooLarge));
    });
}
