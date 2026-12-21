//! Injects dictated text into the currently focused external macOS application
//! by temporarily writing the text to `NSPasteboard`, posting a synthetic
//! Cmd+V via `CGEvent`, and restoring the user's prior pasteboard contents
//! once the target app has read it.

use std::time::Duration;

/// Delay after writing to `NSPasteboard` before posting Cmd+V so `pboard`
/// commits the new string before the target application reads it.
pub(crate) const PRE_PASTE_DELAY: Duration = Duration::from_millis(35);

/// Delay after posting Cmd+V before posting Return when auto-send is active.
const AUTO_SEND_DELAY: Duration = Duration::from_millis(50);

/// Delay after posting Cmd+V before restoring the user's previous clipboard,
/// long enough for Electron/browser/web apps to process the paste event.
pub(crate) const RESTORE_DELAY: Duration = Duration::from_millis(500);

/// Tracks whether the system pasteboard still holds text left behind by an
/// earlier Verun dictation take (e.g. when the prior clipboard held an image or
/// was empty and could not be restored). Never snapshotting our own leftover
/// write prevents Take N from restoring Take N-1's message on a slow target app.
#[derive(Default)]
pub(crate) struct PasteTracker {
    last_written_change_count: Option<isize>,
}

impl PasteTracker {
    pub(crate) fn should_snapshot_before_write(&self, current_count: isize) -> bool {
        self.last_written_change_count != Some(current_count)
    }

    pub(crate) fn record_write(&mut self, after_count: isize) {
        self.last_written_change_count = Some(after_count);
    }

    pub(crate) fn record_restored(&mut self) {
        self.last_written_change_count = None;
    }
}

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
pub fn paste_text_to_active_app(text: &str, auto_send: bool) {
    use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
    use objc2_foundation::{NSData, NSString};
    use std::sync::{Mutex, OnceLock};

    const KVK_ANSI_V: u16 = 9;
    const KVK_RETURN: u16 = 36;
    const MAX_SNAPSHOT_BYTES: usize = 1024 * 1024;

    static PASTE_LOCK: OnceLock<Mutex<PasteTracker>> = OnceLock::new();
    let mut tracker = PASTE_LOCK
        .get_or_init(|| Mutex::new(PasteTracker::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    let write_result = autoreleasepool(|_| {
        let pb = NSPasteboard::generalPasteboard();
        let before_count = pb.changeCount();
        let mut saved: Vec<(String, Vec<u8>)> = Vec::new();
        if tracker.should_snapshot_before_write(before_count) {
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
        }
        pb.clearContents();
        let ns_text = NSString::from_str(text);
        let ok = pb.setString_forType(&ns_text, unsafe { NSPasteboardTypeString });
        if !ok {
            return None;
        }
        Some((saved, pb.changeCount()))
    });

    let Some((saved, after_count)) = write_result else {
        eprintln!("[verun][voice] failed to write transcript to NSPasteboard");
        return;
    };
    tracker.record_write(after_count);

    // Give `pboard` a moment to commit the new string before posting Cmd+V.
    std::thread::sleep(PRE_PASTE_DELAY);

    // Use a Private event source so physical modifier keys (Fn, Shift, Option)
    // cannot bleed into the synthetic Cmd+V event.
    if let Ok(source) = CGEventSource::new(CGEventSourceStateID::Private) {
        if let Ok(down) = CGEvent::new_keyboard_event(source.clone(), KVK_ANSI_V, true) {
            down.set_flags(CGEventFlags::CGEventFlagCommand);
            down.post(CGEventTapLocation::HID);
        }
        if let Ok(up) = CGEvent::new_keyboard_event(source.clone(), KVK_ANSI_V, false) {
            up.set_flags(CGEventFlags::CGEventFlagCommand);
            up.post(CGEventTapLocation::HID);
        }
        if auto_send {
            std::thread::sleep(AUTO_SEND_DELAY);
            if let Ok(down) = CGEvent::new_keyboard_event(source.clone(), KVK_RETURN, true) {
                down.set_flags(CGEventFlags::CGEventFlagNull);
                down.post(CGEventTapLocation::HID);
            }
            if let Ok(up) = CGEvent::new_keyboard_event(source, KVK_RETURN, false) {
                up.set_flags(CGEventFlags::CGEventFlagNull);
                up.post(CGEventTapLocation::HID);
            }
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
        tracker.record_restored();
    });
}

#[cfg(not(target_os = "macos"))]
pub fn paste_text_to_active_app(_text: &str, _auto_send: bool) {}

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

    #[test]
    fn never_snapshots_our_own_previous_dictated_text_on_the_next_take() {
        // Take 1 had nothing text-snapshottable (e.g. an image or empty clipboard),
        // so Take 1's dictated text remained on the clipboard at changeCount = 10.
        let mut tracker = PasteTracker::default();
        assert!(tracker.should_snapshot_before_write(9));
        tracker.record_write(10);

        // Take 2 starts while clipboard is still at changeCount = 10: must NOT
        // snapshot Take 1's dictated text (otherwise restoring it would paste
        // Take 1's message on a slow target app!).
        assert!(!tracker.should_snapshot_before_write(10));
        tracker.record_write(11);

        // Once the user copies something else (changeCount moves to 12), we
        // snapshot and restore their clipboard again.
        assert!(tracker.should_snapshot_before_write(12));
        tracker.record_write(13);
        // After restoring user clipboard, tracker clears our own write marker.
        tracker.record_restored();
        assert!(tracker.should_snapshot_before_write(14));
    }

    #[test]
    fn paste_timings_give_pasteboard_and_target_apps_time_to_commit() {
        assert!(PRE_PASTE_DELAY >= std::time::Duration::from_millis(25));
        assert!(RESTORE_DELAY >= std::time::Duration::from_millis(450));
    }
}
