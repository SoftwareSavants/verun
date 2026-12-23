//! Native macOS `NSMenu` context menu command (`show_context_menu`).
//!
//! Renders Verun's context menus using AppKit's real `NSMenu` on macOS:
//! instant open (no CSS animation lag), native vibrancy/Liquid Glass,
//! native keyboard navigation & type-ahead, native right-aligned shortcuts,
//! native section headers & checkmarks, and red destructive tint.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum NativeMenuItem {
    Action {
        id: usize,
        label: String,
        #[serde(default)]
        shortcut: Option<String>,
        #[serde(default)]
        disabled: bool,
        #[serde(default)]
        danger: bool,
        #[serde(default)]
        checked: bool,
    },
    Separator,
    Heading {
        label: String,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShowContextMenuRequest {
    pub items: Vec<NativeMenuItem>,
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
    #[serde(default)]
    pub placement: Option<String>,
    #[serde(default)]
    pub theme: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedShortcut {
    pub key: String,
    pub command: bool,
    pub shift: bool,
    pub option: bool,
    pub control: bool,
}

/// Strip leading, trailing, and consecutive separators.
pub fn normalize_items(items: &[NativeMenuItem]) -> Vec<NativeMenuItem> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if matches!(item, NativeMenuItem::Separator)
            && (out.is_empty() || matches!(out.last(), Some(NativeMenuItem::Separator)))
        {
            continue;
        }
        out.push(item.clone());
    }
    while matches!(out.last(), Some(NativeMenuItem::Separator)) {
        out.pop();
    }
    out
}

/// Parse display shortcuts like `⌘C`, `⇧⌘V`, `⌥⌘C`, `⌘⌫`, `Ctrl+C`, `F12`, `Shift+F12`
/// into Cocoa `keyEquivalent` + modifier flags.
pub fn parse_shortcut(raw: &str) -> Option<ParsedShortcut> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }

    let mut command = false;
    let mut shift = false;
    let mut option = false;
    let mut control = false;

    // Strip leading macOS modifier glyphs (e.g. `⇧⌘V`, `⌥⌘C`, `⌃` or `⌘C`).
    let mut rest = s;
    loop {
        if let Some(next) = rest.strip_prefix('⌘') {
            command = true;
            rest = next;
        } else if let Some(next) = rest.strip_prefix('⇧') {
            shift = true;
            rest = next;
        } else if let Some(next) = rest.strip_prefix('⌥') {
            option = true;
            rest = next;
        } else if let Some(next) = rest.strip_prefix('⌃') {
            control = true;
            rest = next;
        } else {
            break;
        }
    }

    // Handle `+`-separated tokens (e.g. `Ctrl+Shift+P`, `Shift+F12`, `Cmd+K`).
    let mut key_token = rest.trim();
    if key_token.contains('+') && key_token != "+" {
        let parts: Vec<&str> = key_token.split('+').collect();
        if let Some((last, prefixes)) = parts.split_last() {
            for p in prefixes {
                match p.trim().to_ascii_lowercase().as_str() {
                    "cmd" | "command" | "meta" => command = true,
                    "shift" => shift = true,
                    "alt" | "opt" | "option" => option = true,
                    "ctrl" | "control" => control = true,
                    _ => {}
                }
            }
            key_token = last.trim();
        }
    }

    if key_token.is_empty() {
        return None;
    }

    let key = match key_token {
        "⌫" => "\u{0008}".to_string(),
        "⌦" => "\u{007f}".to_string(),
        "↵" | "↩" => "\r".to_string(),
        "⎋" => "\u{001b}".to_string(),
        "⇥" => "\t".to_string(),
        "↑" => "\u{f700}".to_string(),
        "↓" => "\u{f701}".to_string(),
        "←" => "\u{f702}".to_string(),
        "→" => "\u{f703}".to_string(),
        other => match other.to_ascii_lowercase().as_str() {
            "backspace" => "\u{0008}".to_string(),
            "delete" | "del" => "\u{007f}".to_string(),
            "enter" | "return" => "\r".to_string(),
            "esc" | "escape" => "\u{001b}".to_string(),
            "tab" => "\t".to_string(),
            "space" => " ".to_string(),
            "f1" => "\u{f704}".to_string(),
            "f2" => "\u{f705}".to_string(),
            "f3" => "\u{f706}".to_string(),
            "f4" => "\u{f707}".to_string(),
            "f5" => "\u{f708}".to_string(),
            "f6" => "\u{f709}".to_string(),
            "f7" => "\u{f70a}".to_string(),
            "f8" => "\u{f70b}".to_string(),
            "f9" => "\u{f70c}".to_string(),
            "f10" => "\u{f70d}".to_string(),
            "f11" => "\u{f70e}".to_string(),
            "f12" => "\u{f70f}".to_string(),
            lower if lower.chars().count() == 1 => lower.to_string(),
            _ => return None,
        },
    };

    Some(ParsedShortcut {
        key,
        command,
        shift,
        option,
        control,
    })
}

/// Convert top-left CSS logical coordinates into AppKit `NSView` coordinates for
/// `NSMenu.popUpMenuPositioningItem:nil atLocation:point inView:contentView`.
pub fn compute_popup_point(
    x: f64,
    y: f64,
    placement_above: bool,
    menu_height: f64,
    view_height: f64,
    is_flipped: bool,
) -> (f64, f64) {
    let y_top = if placement_above {
        (y - menu_height).max(4.0)
    } else {
        y
    };
    let view_y = if is_flipped {
        y_top
    } else {
        (view_height - y_top).max(0.0)
    };
    (x, view_y)
}

#[tauri::command]
pub async fn show_context_menu(
    window: tauri::WebviewWindow,
    req: ShowContextMenuRequest,
) -> Result<Option<usize>, String> {
    let items = normalize_items(&req.items);
    if !items
        .iter()
        .any(|i| matches!(i, NativeMenuItem::Action { .. }))
    {
        return Ok(None);
    }

    #[cfg(target_os = "macos")]
    {
        show_macos_context_menu(window, items, req).await
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, items, req);
        Ok(None)
    }
}

#[cfg(target_os = "macos")]
async fn show_macos_context_menu(
    window: tauri::WebviewWindow,
    items: Vec<NativeMenuItem>,
    req: ShowContextMenuRequest,
) -> Result<Option<usize>, String> {
    // Keep window appearance aligned with Verun's light/dark theme so NSMenu
    // matches even when Verun overrides macOS system appearance.
    if let Some(theme) = req.theme.as_deref() {
        let desired = match theme {
            "light" => Some(tauri::Theme::Light),
            "dark" => Some(tauri::Theme::Dark),
            _ => None,
        };
        if let Some(t) = desired {
            if window.theme().ok() != Some(t) {
                let _ = window.set_theme(Some(t));
            }
        }
    }

    let (tx, rx) = tokio::sync::oneshot::channel::<Option<usize>>();
    let win_clone = window.clone();
    window
        .run_on_main_thread(move || {
            let selected = popup_nsmenu_on_main(&win_clone, &items, &req);
            let _ = tx.send(selected);
        })
        .map_err(|e| format!("Failed to dispatch native context menu: {e}"))?;

    rx.await
        .map_err(|_| "Native context menu channel closed".to_string())
}

#[cfg(target_os = "macos")]
fn popup_nsmenu_on_main(
    window: &tauri::WebviewWindow,
    items: &[NativeMenuItem],
    req: &ShowContextMenuRequest,
) -> Option<usize> {
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{define_class, msg_send, sel, AnyThread, DefinedClass};
    use objc2_foundation::{NSDictionary, NSObject, NSPoint, NSRect, NSSize, NSString};
    use std::cell::Cell;

    const NS_EVENT_MODIFIER_SHIFT: usize = 1 << 17;
    const NS_EVENT_MODIFIER_CONTROL: usize = 1 << 18;
    const NS_EVENT_MODIFIER_OPTION: usize = 1 << 19;
    const NS_EVENT_MODIFIER_COMMAND: usize = 1 << 20;

    struct TargetIvars {
        selected: Cell<Option<usize>>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "VerunContextMenuTarget"]
        #[ivars = TargetIvars]
        struct ContextMenuTarget;

        impl ContextMenuTarget {
            #[unsafe(method(handleMenuAction:))]
            fn handle_menu_action(&self, sender: &AnyObject) {
                let tag: isize = unsafe { msg_send![sender, tag] };
                if tag >= 0 {
                    self.ivars().selected.set(Some(tag as usize));
                }
            }
        }
    );

    autoreleasepool(|_| unsafe {
        let Ok(ns_win_ptr) = window.ns_window() else {
            return None;
        };
        let ns_win = ns_win_ptr as *mut AnyObject;
        if ns_win.is_null() {
            return None;
        }
        let content_view: *mut AnyObject = msg_send![ns_win, contentView];
        if content_view.is_null() {
            return None;
        }

        let this = ContextMenuTarget::alloc().set_ivars(TargetIvars {
            selected: Cell::new(None),
        });
        let target: Retained<ContextMenuTarget> = msg_send![super(this), init];

        let menu_cls = AnyClass::get(c"NSMenu")?;
        let menu_item_cls = AnyClass::get(c"NSMenuItem")?;

        let menu_alloc: *mut AnyObject = msg_send![menu_cls, alloc];
        let empty_title = NSString::from_str("");
        let menu_ptr: *mut AnyObject = msg_send![menu_alloc, initWithTitle: &*empty_title];
        let menu = Retained::from_raw(menu_ptr)?;
        let _: () = msg_send![&*menu, setAutoenablesItems: Bool::NO];

        let has_section_header: Bool =
            msg_send![menu_item_cls, respondsToSelector: sel!(sectionHeaderWithTitle:)];

        for item in items {
            match item {
                NativeMenuItem::Separator => {
                    let sep: *mut AnyObject = msg_send![menu_item_cls, separatorItem];
                    if !sep.is_null() {
                        let _: () = msg_send![&*menu, addItem: sep];
                    }
                }
                NativeMenuItem::Heading { label } => {
                    let ns_label = NSString::from_str(label);
                    if has_section_header.as_bool() {
                        let hdr: *mut AnyObject =
                            msg_send![menu_item_cls, sectionHeaderWithTitle: &*ns_label];
                        if !hdr.is_null() {
                            let _: () = msg_send![&*menu, addItem: hdr];
                            continue;
                        }
                    }
                    let alloc: *mut AnyObject = msg_send![menu_item_cls, alloc];
                    let ptr: *mut AnyObject = msg_send![
                        alloc,
                        initWithTitle: &*ns_label,
                        action: Option::<objc2::runtime::Sel>::None,
                        keyEquivalent: &*empty_title
                    ];
                    if let Some(mi) = Retained::from_raw(ptr) {
                        let _: () = msg_send![&*mi, setEnabled: Bool::NO];
                        let _: () = msg_send![&*menu, addItem: &*mi];
                    }
                }
                NativeMenuItem::Action {
                    id,
                    label,
                    shortcut,
                    disabled,
                    danger,
                    checked,
                } => {
                    let ns_label = NSString::from_str(label);
                    let parsed = shortcut.as_deref().and_then(parse_shortcut);
                    let key_equiv = parsed
                        .as_ref()
                        .map(|p| NSString::from_str(&p.key))
                        .unwrap_or_else(|| NSString::from_str(""));

                    let alloc: *mut AnyObject = msg_send![menu_item_cls, alloc];
                    let ptr: *mut AnyObject = msg_send![
                        alloc,
                        initWithTitle: &*ns_label,
                        action: Some(sel!(handleMenuAction:)),
                        keyEquivalent: &*key_equiv
                    ];
                    let Some(mi) = Retained::from_raw(ptr) else {
                        continue;
                    };

                    let _: () = msg_send![&*mi, setTarget: &*target];
                    let _: () = msg_send![&*mi, setTag: *id as isize];
                    let _: () = msg_send![&*mi, setEnabled: Bool::new(!*disabled)];

                    if let Some(sc) = &parsed {
                        let mut mask: usize = 0;
                        if sc.command {
                            mask |= NS_EVENT_MODIFIER_COMMAND;
                        }
                        if sc.shift {
                            mask |= NS_EVENT_MODIFIER_SHIFT;
                        }
                        if sc.option {
                            mask |= NS_EVENT_MODIFIER_OPTION;
                        }
                        if sc.control {
                            mask |= NS_EVENT_MODIFIER_CONTROL;
                        }
                        let _: () = msg_send![&*mi, setKeyEquivalentModifierMask: mask];
                    }

                    if *checked {
                        let _: () = msg_send![&*mi, setState: 1isize];
                    }

                    if *danger && !*disabled {
                        if let (Some(color_cls), Some(font_cls), Some(attr_cls)) = (
                            AnyClass::get(c"NSColor"),
                            AnyClass::get(c"NSFont"),
                            AnyClass::get(c"NSAttributedString"),
                        ) {
                            let red: *mut AnyObject = msg_send![color_cls, systemRedColor];
                            let font: *mut AnyObject = msg_send![font_cls, menuFontOfSize: 0.0f64];
                            if !red.is_null() && !font.is_null() {
                                let k_color = NSString::from_str("NSColor");
                                let k_font = NSString::from_str("NSFont");
                                let attrs: Retained<NSDictionary<NSString, AnyObject>> =
                                    NSDictionary::from_slices(
                                        &[&*k_color, &*k_font],
                                        &[&*red, &*font],
                                    );
                                let attr_alloc: *mut AnyObject = msg_send![attr_cls, alloc];
                                let attr_ptr: *mut AnyObject = msg_send![
                                    attr_alloc,
                                    initWithString: &*ns_label,
                                    attributes: &*attrs
                                ];
                                if let Some(attr_str) = Retained::from_raw(attr_ptr) {
                                    let _: () = msg_send![&*mi, setAttributedTitle: &*attr_str];
                                }
                            }
                        }
                    }

                    let _: () = msg_send![&*menu, addItem: &*mi];
                }
            }
        }

        let location = match (req.x, req.y) {
            (Some(x), Some(y)) => {
                let bounds: NSRect = msg_send![content_view, bounds];
                let is_flipped: Bool = msg_send![content_view, isFlipped];
                let placement_above = req.placement.as_deref() == Some("above");
                let menu_height = if placement_above {
                    let size: NSSize = msg_send![&*menu, size];
                    size.height
                } else {
                    0.0
                };
                let (vx, vy) = compute_popup_point(
                    x,
                    y,
                    placement_above,
                    menu_height,
                    bounds.size.height,
                    is_flipped.as_bool(),
                );
                NSPoint::new(vx, vy)
            }
            _ => {
                let event_cls = AnyClass::get(c"NSEvent")?;
                let screen_pt: NSPoint = msg_send![event_cls, mouseLocation];
                let win_pt: NSPoint = msg_send![ns_win, convertPointFromScreen: screen_pt];
                msg_send![content_view, convertPoint: win_pt, fromView: std::ptr::null::<AnyObject>()]
            }
        };

        let _did_select: Bool = msg_send![
            &*menu,
            popUpMenuPositioningItem: std::ptr::null::<AnyObject>(),
            atLocation: location,
            inView: content_view
        ];

        target.ivars().selected.get()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_shortcut_handles_macos_glyphs_and_modifiers() {
        assert_eq!(
            parse_shortcut("⌘C"),
            Some(ParsedShortcut {
                key: "c".into(),
                command: true,
                shift: false,
                option: false,
                control: false,
            })
        );
        assert_eq!(
            parse_shortcut("⇧⌘V"),
            Some(ParsedShortcut {
                key: "v".into(),
                command: true,
                shift: true,
                option: false,
                control: false,
            })
        );
        assert_eq!(
            parse_shortcut("⌥⌘C"),
            Some(ParsedShortcut {
                key: "c".into(),
                command: true,
                shift: false,
                option: true,
                control: false,
            })
        );
        assert_eq!(
            parse_shortcut("⌘⌫"),
            Some(ParsedShortcut {
                key: "\u{0008}".into(),
                command: true,
                shift: false,
                option: false,
                control: false,
            })
        );
    }

    #[test]
    fn parse_shortcut_handles_word_modifiers_and_function_keys() {
        assert_eq!(
            parse_shortcut("Ctrl+Shift+P"),
            Some(ParsedShortcut {
                key: "p".into(),
                command: false,
                shift: true,
                option: false,
                control: true,
            })
        );
        assert_eq!(
            parse_shortcut("F12"),
            Some(ParsedShortcut {
                key: "\u{f70f}".into(),
                command: false,
                shift: false,
                option: false,
                control: false,
            })
        );
        assert_eq!(parse_shortcut(""), None);
    }

    #[test]
    fn normalize_items_strips_redundant_separators() {
        let items = vec![
            NativeMenuItem::Separator,
            NativeMenuItem::Action {
                id: 0,
                label: "Copy".into(),
                shortcut: Some("⌘C".into()),
                disabled: false,
                danger: false,
                checked: false,
            },
            NativeMenuItem::Separator,
            NativeMenuItem::Separator,
            NativeMenuItem::Action {
                id: 1,
                label: "Paste".into(),
                shortcut: None,
                disabled: false,
                danger: false,
                checked: false,
            },
            NativeMenuItem::Separator,
        ];
        let norm = normalize_items(&items);
        assert_eq!(norm.len(), 3);
        assert!(matches!(norm[0], NativeMenuItem::Action { id: 0, .. }));
        assert!(matches!(norm[1], NativeMenuItem::Separator));
        assert!(matches!(norm[2], NativeMenuItem::Action { id: 1, .. }));
    }

    #[test]
    fn compute_popup_point_handles_flipped_unflipped_and_above_placement() {
        // Non-flipped NSView (standard macOS): bottom-left origin
        assert_eq!(compute_popup_point(100.0, 50.0, false, 0.0, 1000.0, false), (100.0, 950.0));
        // Placement "above": y is bottom anchor, shift up by menu_height
        assert_eq!(compute_popup_point(200.0, 954.0, true, 180.0, 1000.0, false), (200.0, 226.0));
        // Flipped NSView: top-left origin
        assert_eq!(compute_popup_point(100.0, 50.0, false, 0.0, 1000.0, true), (100.0, 50.0));
        assert_eq!(compute_popup_point(200.0, 100.0, true, 180.0, 1000.0, true), (200.0, 4.0));
    }
}
