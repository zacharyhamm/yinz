use crate::resume::ClipboardText;
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
use objc2_foundation::{
    NSRange, NSString, NSStringEncodingConversionOptions, NSUTF8StringEncoding,
};
use yinz_client::update::resume::MAX_RESUME_BYTES;

/// Read text from `pasteboard`. Production passes the general pasteboard; tests
/// pass a uniquely named one.
#[expect(unsafe_code, reason = "objc2 leaves every foreign constant unsafe")]
pub(super) fn read_text(pasteboard: &NSPasteboard) -> ClipboardText {
    autoreleasepool(|_| {
        // AppKit returns complete objects. This call runs in the disposable reader,
        // and the byte budget is checked before copying a string out of AppKit.
        let Some(items) = pasteboard.pasteboardItems() else {
            return ClipboardText::Indeterminate;
        };
        if items.is_empty() {
            return ClipboardText::Absent;
        }
        for item in items.iter() {
            // SAFETY: AppKit provides this constant pasteboard type for the lifetime of the process.
            if let Some(text) = item.stringForType(unsafe { NSPasteboardTypeString }) {
                return bounded_utf8(&text, MAX_RESUME_BYTES);
            }
        }
        ClipboardText::Indeterminate
    })
}

#[expect(
    unsafe_code,
    reason = "objc2 leaves calls that write through raw pointers unsafe"
)]
fn bounded_utf8(text: &NSString, limit: usize) -> ClipboardText {
    let units = text.len_utf16();
    if units > limit {
        return ClipboardText::TooLarge;
    }
    let len = text.len();
    if len > limit {
        return ClipboardText::TooLarge;
    }
    if units == 0 {
        return ClipboardText::Text(String::new());
    }
    if len == 0 {
        return ClipboardText::Indeterminate;
    }
    let mut bytes = vec![0u8; len];
    let mut written = 0;
    let mut remaining = NSRange::new(0, units);
    // SAFETY: All out pointers are writable and the buffer has the declared length.
    // Using the exact byte count preserves embedded NUL characters.
    let converted = unsafe {
        text.getBytes_maxLength_usedLength_encoding_options_range_remainingRange(
            bytes.as_mut_ptr().cast(),
            len,
            &mut written,
            NSUTF8StringEncoding,
            NSStringEncodingConversionOptions::empty(),
            NSRange::new(0, units),
            &mut remaining,
        )
    };
    if !converted || written != len || remaining.length != 0 {
        return ClipboardText::Indeterminate;
    }
    String::from_utf8(bytes).map_or(ClipboardText::Indeterminate, ClipboardText::Text)
}

#[cfg(test)]
#[path = "../../unit/clipboard_capture_macos.rs"]
mod tests;
