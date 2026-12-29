//! Show/paint helpers for the overlay window, ported from the original
//! Floating Lyrics wrapper.
//!
//! The overlay covers the whole monitor and is transparent over the desktop.
//! It is created hidden, then mapped fully transparent at startup ([`prepare`])
//! and only made opaque once the lyrics page has loaded ([`reveal`]): showing
//! it opaquely for the first time can reveal the not-yet-painted webview
//! surface for a frame. The DWM window transitions are disabled as well
//! because they read as a flicker.

use tauri::WebviewWindow;

/// Layered-window alpha: 0 hides the whole window without unmapping it.
#[cfg(target_os = "windows")]
pub fn set_alpha(window: &WebviewWindow, alpha: u8) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, SetLayeredWindowAttributes, SetWindowLongW, GWL_EXSTYLE, LWA_ALPHA,
        WS_EX_LAYERED,
    };

    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    let hwnd = hwnd.0;
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        if style & WS_EX_LAYERED as i32 == 0 {
            SetWindowLongW(hwnd, GWL_EXSTYLE, style | WS_EX_LAYERED as i32);
        }
        SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
    }
}

#[cfg(target_os = "macos")]
pub fn set_alpha(window: &WebviewWindow, alpha: u8) {
    use objc2_app_kit::NSWindow;

    let value = alpha as f64 / 255.0;
    let win = window.clone();
    let _ = window.run_on_main_thread(move || {
        if let Ok(ns_window_ptr) = win.ns_window() {
            unsafe {
                let ns_window = &*(ns_window_ptr as *const NSWindow);
                ns_window.setAlphaValue(value);
            }
        }
    });
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub fn set_alpha(window: &WebviewWindow, alpha: u8) {
    let opacity = (alpha as f64 / 255.0).clamp(0.0, 1.0);
    let _ = window.eval(format!(
        "document.documentElement.style.opacity='{opacity:.3}';"
    ));
}

/// Click-through via the window's extended style, like [`set_alpha`].
///
/// Deliberately not `window.set_ignore_cursor_events`: tao rewrites the whole
/// window style from its cached flags on any change, and its cache still says
/// the window is hidden (it was shown directly in [`prepare`]). Toggling
/// click-through through tao therefore calls `ShowWindow(SW_HIDE)` and the
/// overlay disappears for good - which is exactly what Alt+Shift+F used to do.
#[cfg(target_os = "windows")]
pub fn set_click_through(window: &WebviewWindow, enabled: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, SetWindowLongW, GWL_EXSTYLE, WS_EX_LAYERED, WS_EX_TRANSPARENT,
    };

    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    let hwnd = hwnd.0;
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let next = if enabled {
            style | WS_EX_TRANSPARENT as i32 | WS_EX_LAYERED as i32
        } else {
            style & !(WS_EX_TRANSPARENT as i32)
        };
        if next != style {
            SetWindowLongW(hwnd, GWL_EXSTYLE, next);
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn set_click_through(window: &WebviewWindow, enabled: bool) {
    let _ = window.set_ignore_cursor_events(enabled);
}

/// True when the OS has the overlay mapped on screen. Uses the real window
/// state instead of tao's cached flags, because [`prepare`] shows the window
/// directly (see below) without going through tao.
pub fn is_shown(window: &WebviewWindow) -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;

        match window.hwnd() {
            Ok(hwnd) => unsafe { IsWindowVisible(hwnd.0) != 0 },
            Err(_) => false,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        window.is_visible().unwrap_or(false)
    }
}

/// Maps the overlay fully transparent, without activating it, early in
/// startup - before the lyrics page is loaded. The webview then presents
/// frames continuously, so [`reveal`] can raise the alpha without ever
/// exposing an unpainted surface (that first-frame flash is what the old
/// wrapper avoided by showing its window before loading the page).
pub fn prepare(window: &WebviewWindow) {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_SHOWNOACTIVATE};

        if is_shown(window) {
            return;
        }
        set_alpha(window, 0);
        if let Ok(hwnd) = window.hwnd() {
            unsafe {
                ShowWindow(hwnd.0, SW_SHOWNOACTIVATE);
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        // tao's cursor-ignore request unwraps the GTK window's `GdkWindow`,
        // which does not exist until the widget is realized. The overlay is
        // created hidden, so realize it now without mapping it; startup
        // click-through requests queued before the event loop runs then find
        // a valid GDK window.
        use gtk::prelude::WidgetExt;
        if let Ok(gtk_window) = window.gtk_window() {
            gtk_window.realize();
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = window;
    }
}

/// Makes the overlay fully opaque. It was already mapped by [`prepare`], so
/// this is just the alpha ramp; only if that never happened is it shown now.
pub fn reveal(window: &WebviewWindow) {
    if !is_shown(window) {
        let _ = window.show();
    }
    set_alpha(window, 255);
}

/// Windows-side visual tweaks for the overlay: no rounded corners, no border
/// and no show/hide transition animation (which reads as a flicker).
#[cfg(target_os = "windows")]
pub fn apply_visual_tweaks(window: &WebviewWindow) {
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_TRANSITIONS_FORCEDISABLED,
        DWMWA_WINDOW_CORNER_PREFERENCE,
    };

    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    let hwnd = hwnd.0;
    const DWMWCP_DONOTROUND: u32 = 1;
    unsafe {
        let disable: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED as u32,
            &disable as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let corner = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            &corner as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let border: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR as u32,
            &border as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

#[cfg(target_os = "macos")]
pub fn apply_visual_tweaks(window: &WebviewWindow) {
    use objc2_app_kit::{NSWindow, NSWindowCollectionBehavior};

    let win = window.clone();
    let _ = window.run_on_main_thread(move || {
        if let Ok(ns_window_ptr) = win.ns_window() {
            unsafe {
                let ns_window = &*(ns_window_ptr as *const NSWindow);
                let behavior = NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::Stationary
                    | NSWindowCollectionBehavior::IgnoresCycle;
                ns_window.setCollectionBehavior(behavior);
                ns_window.setHasShadow(false);
            }
        }
    });
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub fn apply_visual_tweaks(_window: &WebviewWindow) {}
