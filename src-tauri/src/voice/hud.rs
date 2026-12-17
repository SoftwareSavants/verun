//! Non-activating floating HUD pill shown while dictating outside Verun so the
//! user sees live listening/level/transcribing feedback without stealing focus
//! from the active macOS application.

use tauri::{AppHandle, Manager, PhysicalPosition, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

pub const VOICE_HUD_WINDOW: &str = "voice-hud";

const HUD_WIDTH: f64 = 200.0;
const HUD_HEIGHT: f64 = 48.0;

fn monitor_under_cursor(app: &AppHandle) -> Option<tauri::Monitor> {
    let cursor = app.cursor_position().ok()?;
    let monitors = app.available_monitors().ok()?;
    monitors.into_iter().find(|m| {
        let pos = m.position();
        let size = m.size();
        let x0 = pos.x as f64;
        let y0 = pos.y as f64;
        let x1 = x0 + size.width as f64;
        let y1 = y0 + size.height as f64;
        cursor.x >= x0 && cursor.x < x1 && cursor.y >= y0 && cursor.y < y1
    })
}

fn position_bottom_center(app: &AppHandle, win: &WebviewWindow) {
    let monitor = monitor_under_cursor(app)
        .or_else(|| app.primary_monitor().ok().flatten())
        .or_else(|| win.current_monitor().ok().flatten());
    let Some(monitor) = monitor else { return };
    let scale = monitor.scale_factor();
    let size = monitor.size();
    let origin = monitor.position();
    let hud_w = (HUD_WIDTH * scale) as i32;
    let hud_h = (HUD_HEIGHT * scale) as i32;
    let margin = (72.0 * scale) as i32;
    let x = origin.x + (size.width as i32 - hud_w) / 2;
    let y = origin.y + size.height as i32 - hud_h - margin;
    let _ = win.set_position(PhysicalPosition::new(x, y));
}

#[cfg(target_os = "macos")]
fn show_non_activating(win: &WebviewWindow) {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;

    let Ok(ptr) = win.ns_window() else {
        let _ = win.show();
        return;
    };
    let ns_win = ptr as *mut AnyObject;
    if ns_win.is_null() {
        let _ = win.show();
        return;
    }
    // NSStatusWindowLevel (25) floats above normal & fullscreen apps;
    // CanJoinAllSpaces (1 << 0) | Stationary (1 << 4) | FullScreenAuxiliary (1 << 8)
    // keeps the pill visible on every Space without switching Spaces or stealing focus.
    const NS_STATUS_WINDOW_LEVEL: isize = 25;
    const COLLECTION_BEHAVIOR: usize = (1 << 0) | (1 << 4) | (1 << 8);
    unsafe {
        let _: () = msg_send![ns_win, setLevel: NS_STATUS_WINDOW_LEVEL];
        let _: () = msg_send![ns_win, setCollectionBehavior: COLLECTION_BEHAVIOR];
        let _: () = msg_send![ns_win, setHidesOnDeactivate: false];
        let _: () = msg_send![ns_win, setHasShadow: false];
        let _: () = msg_send![ns_win, orderFrontRegardless];
    }
}

#[cfg(not(target_os = "macos"))]
fn show_non_activating(win: &WebviewWindow) {
    let _ = win.show();
}

fn get_or_create_hud(handle: &AppHandle) -> Option<WebviewWindow> {
    if let Some(existing) = handle.get_webview_window(VOICE_HUD_WINDOW) {
        return Some(existing);
    }
    let url = WebviewUrl::App("index.html?windowType=voice-hud".into());
    let builder = WebviewWindowBuilder::new(handle, VOICE_HUD_WINDOW, url)
        .title("Verun Dictation")
        .inner_size(HUD_WIDTH, HUD_HEIGHT)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .resizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible_on_all_workspaces(true)
        .focused(false)
        .visible(false);
    match builder.build() {
        Ok(w) => {
            let _ = w.set_ignore_cursor_events(true);
            Some(w)
        }
        Err(e) => {
            eprintln!("[verun][voice] could not create HUD window: {e}");
            None
        }
    }
}

/// Pre-create the hidden HUD webview when global dictation is enabled so the
/// first dictation in an external app shows the pill immediately.
pub fn prewarm_hud(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let _ = get_or_create_hud(&handle);
    });
}

pub fn show_hud(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(win) = get_or_create_hud(&handle) else {
            return;
        };
        position_bottom_center(&handle, &win);
        show_non_activating(&win);
    });
}

pub fn hide_hud(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = handle.get_webview_window(VOICE_HUD_WINDOW) {
            let _ = win.hide();
        }
    });
}
