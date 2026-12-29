//! Prevent macOS App Nap from throttling the Mobile Companion WebSocket,
//! SQLite queries, and Whisper voice worker when Verun Desktop is unfocused,
//! minimized, or hidden behind other windows.
//!
//! Uses `NSActivityOptions::UserInitiatedAllowingIdleSystemSleep` so macOS
//! keeps timers, network I/O, and CPU QoS responsive while still allowing
//! normal idle system sleep.

#[cfg(target_os = "macos")]
mod imp {
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_foundation::{NSActivityOptions, NSObjectProtocol, NSProcessInfo, NSString};

    pub struct AppNapGuard {
        token: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    }

    // NSProcessInfo's activity tokens are documented thread-safe for beginActivity/endActivity.
    unsafe impl Send for AppNapGuard {}
    unsafe impl Sync for AppNapGuard {}

    impl AppNapGuard {
        pub fn acquire(reason: &str) -> Self {
            let info = NSProcessInfo::processInfo();
            let ns_reason = NSString::from_str(reason);
            let token = info.beginActivityWithOptions_reason(
                NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
                &ns_reason,
            );
            Self { token }
        }
    }

    impl Drop for AppNapGuard {
        fn drop(&mut self) {
            let info = NSProcessInfo::processInfo();
            unsafe {
                info.endActivity(&self.token);
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub struct AppNapGuard;

    impl AppNapGuard {
        pub fn acquire(_reason: &str) -> Self {
            Self
        }
    }
}

pub use imp::AppNapGuard;
