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
