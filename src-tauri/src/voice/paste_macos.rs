//! Injects dictated text into the currently focused external macOS application
//! by temporarily writing the text to `NSPasteboard`, posting a synthetic
//! Cmd+V via `CGEvent`, and restoring the user's prior pasteboard contents
//! once the target app has read it.

/// Returns true if the pasteboard has not been overwritten by the user since
/// our temporary write, so it is safe to restore the prior clipboard contents.
pub(crate) fn should_restore_clipboard(after_write_count: isize, current_count: isize) -> bool {
    after_write_count == current_count
}

/// Only snapshot lightweight text flavors so restoring the user's clipboard
/// never triggers slow lazy data providers (Continuity, TIFF/PNG/PDF renders)
/// or copies large binary payloads.
pub(crate) fn should_snapshot_pasteboard_type(uti: &str) -> bool {
    matches!(
        uti,
        "public.utf8-plain-text" | "public.html" | "public.rtf"
    )
}

#[cfg(target_os = "macos")]
pub fn paste_text_to_active_app(text: &str) {
    use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
    use objc2_foundation::{NSData, NSString};
    use std::time::Duration;

    const KVK_ANSI_V: u16 = 9;
    const RESTORE_DELAY: Duration = Duration::from_millis(220);
    const MAX_SNAPSHOT_BYTES: usize = 1024 * 1024;

    let (saved, after_count) = autoreleasepool(|_| {
        let pb = NSPasteboard::generalPasteboard();
        let mut saved: Vec<(String, Vec<u8>)> = Vec::new();
        if let Some(types) = pb.types() {
            for t in types.iter() {
                let uti = t.to_string();
                if !should_snapshot_pasteboard_type(&uti) {
                    continue;
                }
                if let Some(data) = pb.dataForType(&t) {
                    let bytes = unsafe { data.as_bytes_unchecked() };
                    if bytes.len() <= MAX_SNAPSHOT_BYTES {
                        saved.push((uti, bytes.to_vec()));
                    }
                }
            }
        }
        pb.clearContents();
        let ns_text = NSString::from_str(text);
        pb.setString_forType(&ns_text, unsafe { NSPasteboardTypeString });
        (saved, pb.changeCount())
    });

    if let Ok(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) {
        if let Ok(down) = CGEvent::new_keyboard_event(source.clone(), KVK_ANSI_V, true) {
            down.set_flags(CGEventFlags::CGEventFlagCommand);
            down.post(CGEventTapLocation::HID);
        }
        if let Ok(up) = CGEvent::new_keyboard_event(source, KVK_ANSI_V, false) {
            up.set_flags(CGEventFlags::CGEventFlagCommand);
            up.post(CGEventTapLocation::HID);
        }
    }

    if saved.is_empty() {
        return;
    }

    std::thread::sleep(RESTORE_DELAY);

    autoreleasepool(|_| {
        let pb = NSPasteboard::generalPasteboard();
        if !should_restore_clipboard(after_count, pb.changeCount()) {
            return;
        }
        pb.clearContents();
        for (ty, bytes) in saved {
            let ns_ty = NSString::from_str(&ty);
            let ns_data = NSData::with_bytes(&bytes);
            pb.setData_forType(Some(&ns_data), &ns_ty);
        }
    });
}

#[cfg(not(target_os = "macos"))]
pub fn paste_text_to_active_app(_text: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_clipboard_only_when_change_count_is_unchanged() {
        assert!(should_restore_clipboard(42, 42));
        assert!(!should_restore_clipboard(42, 43));
    }

    #[test]
    fn snapshots_only_lightweight_text_pasteboard_types() {
        assert!(should_snapshot_pasteboard_type("public.utf8-plain-text"));
        assert!(should_snapshot_pasteboard_type("public.html"));
        assert!(should_snapshot_pasteboard_type("public.rtf"));
        assert!(!should_snapshot_pasteboard_type("public.png"));
        assert!(!should_snapshot_pasteboard_type("public.tiff"));
        assert!(!should_snapshot_pasteboard_type("public.file-url"));
    }
}
