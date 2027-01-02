use crate::resume::ClipboardText;
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSPasteboard;
use objc2_foundation::{ns_string, NSString};
use yinz_client::update::resume::MAX_RESUME_BYTES;

/// The value of `NSPasteboardTypeString`, which objc2 leaves unsafe to read.
fn text_type() -> &'static NSString {
    ns_string!("public.utf8-plain-text")
}

/// Read text from `pasteboard`. Production passes the general pasteboard; tests
/// pass a uniquely named one.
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
            if let Some(text) = item.stringForType(text_type()) {
                return bounded_utf8(&text, MAX_RESUME_BYTES);
            }
        }
        ClipboardText::Indeterminate
    })
}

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
    // Keeps embedded NUL characters. It expects text that UTF-8 can represent, which a length
    // above zero shows.
    ClipboardText::Text(text.to_string())
}

#[cfg(test)]
#[path = "../../unit/clipboard_capture_macos.rs"]
mod tests;
