//! Keeps the overlay above other windows and fitted to its monitor.
//!
//! tao's `set_always_on_top` alone is only best effort: re-showing the window,
//! toggling click-through or another app activating can drop the topmost bit.
//! Backing it with a direct `SetWindowPos(HWND_TOPMOST)` and checking every
//! 1.2 s while the preference is on keeps it reliable — while skipping when a
//! fullscreen app is in front, so games and fullscreen video can cover the
//! overlay. The same lightweight guard thread also checks monitor geometry
//! every 3rd tick (~3.6 s) instead of spawning a separate polling thread.

use std::thread;
use std::time::Duration;

use tauri::WebviewWindow;

const GUARD_TICK: Duration = Duration::from_millis(1200);
const GEOMETRY_EVERY_N_TICKS: u32 = 3;

/// Applies `enabled` to `window`.
///
/// On Windows this is a direct `SetWindowPos`, skipped when the z-order bit is
/// already right. Going through tao would rewrite the window style from its
/// cached flags, which still say "hidden" (the overlay is shown directly in
/// [`crate::window::prepare`]) and would hide the window.
pub fn apply(window: &WebviewWindow, enabled: bool) {
    #[cfg(target_os = "windows")]
    {
        if is_topmost(window) != enabled {
            set_hwnd_topmost(window, enabled);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let currently = window.is_always_on_top().unwrap_or(!enabled);
        if currently != enabled {
            let _ = window.set_always_on_top(enabled);
        }
    }
}

/// Runs a single background guard for topmost z-order (every 1.2 s) and
/// monitor geometry recovery (every ~3.6 s).
pub fn start_overlay_guard(
    window: WebviewWindow,
    always_on_top: impl Fn() -> bool + Send + 'static,
    sync_geometry: impl Fn(&WebviewWindow) + Send + 'static,
) {
    thread::spawn(move || {
        let mut tick: u32 = 0;
        loop {
            thread::sleep(GUARD_TICK);
            tick = tick.wrapping_add(1);

            if tick % GEOMETRY_EVERY_N_TICKS == 0 {
                sync_geometry(&window);
            }

            if !always_on_top() || !crate::window::is_shown(&window) {
                continue;
            }
            #[cfg(target_os = "windows")]
            if foreground_fullscreen(&window) {
                continue;
            }
            apply(&window, true);
        }
    });
}

/// One-shot HWND_TOPMOST/HWND_NOTOPMOST call; never moves, resizes or
/// activates the window.
#[cfg(target_os = "windows")]
fn set_hwnd_topmost(window: &WebviewWindow, enabled: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
    };

    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    unsafe {
        SetWindowPos(
            hwnd.0,
            if enabled {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            },
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// Reads the topmost bit straight from the window style.
#[cfg(target_os = "windows")]
fn is_topmost(window: &WebviewWindow) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongW, WS_EX_TOPMOST,
    };

    let Ok(hwnd) = window.hwnd() else {
        return false;
    };
    unsafe { GetWindowLongW(hwnd.0, GWL_EXSTYLE) & WS_EX_TOPMOST as i32 != 0 }
}

/// True when the foreground window is a visible, non-minimized window that
/// covers its whole monitor (a fullscreen app or video).
#[cfg(target_os = "windows")]
fn foreground_fullscreen(window: &WebviewWindow) -> bool {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowRect, IsIconic, IsWindowVisible,
    };

    let Ok(own) = window.hwnd() else {
        return false;
    };
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.is_null() || foreground == own.0 {
        return false;
    }
    if unsafe { IsWindowVisible(foreground) } == 0 || unsafe { IsIconic(foreground) } != 0 {
        return false;
    }

    let empty = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let mut rect = empty;
    if unsafe { GetWindowRect(foreground, &mut rect) } == 0 {
        return false;
    }

    let foreground_monitor = unsafe { MonitorFromWindow(foreground, MONITOR_DEFAULTTONEAREST) };
    let own_monitor = unsafe { MonitorFromWindow(own.0, MONITOR_DEFAULTTONEAREST) };
    if foreground_monitor != own_monitor {
        return false;
    }

    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        rcMonitor: empty,
        rcWork: empty,
        dwFlags: 0,
    };
    if unsafe { GetMonitorInfoW(foreground_monitor, &mut info) } == 0 {
        return false;
    }

    let bounds = info.rcMonitor;
    let close = |a: i32, b: i32| (a - b).abs() <= 2;
    close(rect.left, bounds.left)
        && close(rect.top, bounds.top)
        && close(rect.right, bounds.right)
        && close(rect.bottom, bounds.bottom)
}
