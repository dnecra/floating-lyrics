//! Hide the overlay while the cursor is over a hover zone (the rendered lyric
//! lines or the song-info card).
//!
//! The lyrics page reports the zones' rectangles through the
//! [`update_layout_container_bounds`] command (see `scripts/layout-hover-bounds.js`,
//! injected by the main window's page-load handler). A poller compares those
//! rectangles with the global cursor position and fades the window out while the
//! cursor is inside any of them, bringing it back half a second after the cursor
//! leaves.
//!
//! Hiding is done with the layered-window alpha, not `hide()`: the webview keeps
//! running (so the reported bounds stay valid) and the window never has to be
//! re-shown.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use tauri::WebviewWindow;

use crate::window::set_alpha;

const POLL: Duration = Duration::from_millis(90);
const SHOW_DELAY: Duration = Duration::from_millis(500);
const FADE_STEPS: u32 = 8;
const FADE_STEP: Duration = Duration::from_millis(22);

/// The bounds script, evaluated in the lyrics webview after each page load.
pub const LAYOUT_SCRIPT: &str = include_str!("../scripts/layout-hover-bounds.js");

/// Tray toggle: while disabled the overlay never hides on hover.
static DISABLED: AtomicBool = AtomicBool::new(false);
/// Temporary override (Alt+Shift+F held or tray latch): always show, never hide.
static INTERACTION_OVERRIDE: AtomicBool = AtomicBool::new(false);
static HOVER_RECTS: Mutex<Vec<HoverRect>> = Mutex::new(Vec::new());
static HIDDEN_BY_HOVER: AtomicBool = AtomicBool::new(false);
/// Cached `(x, y, scale_factor)` of the overlay window so the 90ms loop avoids
/// querying tao/Win32 on every tick.
static WINDOW_GEOMETRY: Mutex<Option<(i32, i32, f64)>> = Mutex::new(None);
/// Bumped whenever hover rects or window geometry change so an idle cursor can
/// reuse its previous hit-test result without locking `HOVER_RECTS`.
static GEOMETRY_REV: AtomicU64 = AtomicU64::new(1);

/// A hover zone reported by the page, in CSS px relative to the viewport.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
pub struct HoverRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl HoverRect {
    fn sanitized(self) -> Option<Self> {
        let finite = [self.x, self.y, self.width, self.height]
            .iter()
            .all(|value| value.is_finite());
        (finite && self.width > 0.0 && self.height > 0.0).then_some(self)
    }

    fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x <= self.x + self.width && y >= self.y && y <= self.y + self.height
    }
}

/// Stores the hover zones' rects (CSS px, viewport-relative). Called from the
/// page; an empty list means there is nothing to hide over.
#[tauri::command]
pub fn update_layout_container_bounds(rects: Vec<HoverRect>) {
    let clean: Vec<HoverRect> = rects.into_iter().filter_map(HoverRect::sanitized).collect();
    *HOVER_RECTS
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = clean;
    GEOMETRY_REV.fetch_add(1, Ordering::Release);
}

/// Updates the cached window origin and scale factor (called when the window
/// moves, resizes, or changes DPI).
pub fn refresh_window_geometry(window: &WebviewWindow) {
    let Ok(position) = window.inner_position() else {
        return;
    };
    let scale = window.scale_factor().unwrap_or(1.0);
    if !scale.is_finite() || scale <= 0.0 {
        return;
    }
    *WINDOW_GEOMETRY
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some((position.x, position.y, scale));
    GEOMETRY_REV.fetch_add(1, Ordering::Release);
}

/// Starts the hover controller for `window` (runs until the process exits).
pub fn start(window: WebviewWindow) {
    refresh_window_geometry(&window);
    thread::spawn(move || run(&window));
}

/// Forgets the last reported rects (the page navigated away from the lyrics).
pub fn reset_layout() {
    HOVER_RECTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
    GEOMETRY_REV.fetch_add(1, Ordering::Release);
}

/// Aborts any active hover-hide before the wrapper explicitly reveals the window
/// at full opacity, preventing a concurrent fade-hide or stale fade-show flicker.
pub fn on_reveal() {
    reset_layout();
    HIDDEN_BY_HOVER.store(false, Ordering::SeqCst);
}

pub fn set_disabled(disabled: bool) {
    DISABLED.store(disabled, Ordering::SeqCst);
}

/// While active the window is forced visible and hover hiding is suspended.
pub fn set_interaction_override(active: bool) {
    INTERACTION_OVERRIDE.store(active, Ordering::SeqCst);
}

pub fn disabled() -> bool {
    DISABLED.load(Ordering::SeqCst)
}

fn has_layout() -> bool {
    !HOVER_RECTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .is_empty()
}

fn should_abort_hide() -> bool {
    INTERACTION_OVERRIDE.load(Ordering::Acquire)
        || !crate::click_through_enabled()
        || disabled()
        || !has_layout()
}

fn run(window: &WebviewWindow) {
    let mut pending_show: Option<Instant> = None;
    // Set while a hold runs. When it ends the cursor is usually still on the
    // lyric area, so hide-on-hover waits until the cursor has left it once -
    // otherwise every Alt+Shift+F would flash the overlay out right away.
    let mut wait_for_leave = false;
    let mut last_cursor: Option<(i32, i32)> = None;
    let mut last_rev: u64 = 0;
    let mut last_inside = false;

    loop {
        thread::sleep(POLL);

        // Alt+Shift+F held (or tray latch): show immediately, never hide.
        if INTERACTION_OVERRIDE.load(Ordering::SeqCst) {
            pending_show = None;
            wait_for_leave = true;
            if HIDDEN_BY_HOVER.swap(false, Ordering::SeqCst) {
                set_alpha(window, 255);
            }
            continue;
        }

        // Only hide while the overlay is click-through and has reported zones.
        if !crate::click_through_enabled() || disabled() || !has_layout() {
            pending_show = None;
            wait_for_leave = false;
            last_cursor = None;
            last_inside = false;
            if HIDDEN_BY_HOVER.swap(false, Ordering::SeqCst) {
                fade_show(window);
            }
            continue;
        }

        let scale = WINDOW_GEOMETRY
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .map(|(_, _, scale)| scale)
            .unwrap_or(1.0);
        let inside = match cursor_position(scale) {
            None => false,
            Some(pos) => {
                let rev = GEOMETRY_REV.load(Ordering::Acquire);
                if last_cursor == Some(pos) && last_rev == rev {
                    last_inside
                } else {
                    let result = point_inside_layout(window, pos);
                    last_cursor = Some(pos);
                    last_rev = rev;
                    last_inside = result;
                    result
                }
            }
        };

        if inside {
            if wait_for_leave {
                continue;
            }
            pending_show = None;
            if !HIDDEN_BY_HOVER.load(Ordering::SeqCst) {
                HIDDEN_BY_HOVER.store(true, Ordering::SeqCst);
                if !fade_hide(window) {
                    // Interrupted mid-fade by interaction override / toggle:
                    // restore immediately so we never leave alpha at 0.
                    HIDDEN_BY_HOVER.store(false, Ordering::SeqCst);
                    set_alpha(window, 255);
                }
            }
        } else {
            wait_for_leave = false;
            if HIDDEN_BY_HOVER.load(Ordering::SeqCst) {
                match pending_show {
                    None => pending_show = Some(Instant::now() + SHOW_DELAY),
                    Some(deadline) if Instant::now() >= deadline => {
                        pending_show = None;
                        HIDDEN_BY_HOVER.store(false, Ordering::SeqCst);
                        fade_show(window);
                    }
                    Some(_) => {}
                }
            } else {
                pending_show = None;
            }
        }
    }
}

/// True when `cursor` (physical screen coordinates) sits inside any hover rect.
fn point_inside_layout(window: &WebviewWindow, (cursor_x, cursor_y): (i32, i32)) -> bool {
    let geometry = *WINDOW_GEOMETRY
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let (win_x, win_y, scale) = match geometry {
        Some(cached) => cached,
        None => {
            refresh_window_geometry(window);
            match *WINDOW_GEOMETRY
                .lock()
                .unwrap_or_else(|error| error.into_inner())
            {
                Some(cached) => cached,
                None => return false,
            }
        }
    };

    let x = (cursor_x - win_x) as f64 / scale;
    let y = (cursor_y - win_y) as f64 / scale;

    HOVER_RECTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .any(|rect| rect.contains(x, y))
}

/// Fades the overlay out. Returns `false` if interrupted before finishing.
fn fade_hide(window: &WebviewWindow) -> bool {
    for step in (0..=FADE_STEPS).rev() {
        if should_abort_hide() {
            return false;
        }
        set_alpha(window, alpha(step));
        thread::sleep(FADE_STEP);
    }
    !should_abort_hide()
}

fn fade_show(window: &WebviewWindow) {
    for step in 0..=FADE_STEPS {
        if INTERACTION_OVERRIDE.load(Ordering::Acquire) {
            set_alpha(window, 255);
            return;
        }
        set_alpha(window, alpha(step));
        thread::sleep(FADE_STEP);
    }
    set_alpha(window, 255);
}

fn alpha(step: u32) -> u8 {
    ((step as f64 / FADE_STEPS as f64) * 255.0).round() as u8
}

#[cfg(target_os = "windows")]
fn cursor_position(_scale: f64) -> Option<(i32, i32)> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let mut point = POINT { x: 0, y: 0 };
    (unsafe { GetCursorPos(&mut point) } != 0).then_some((point.x, point.y))
}

#[cfg(target_os = "macos")]
fn cursor_position(scale: f64) -> Option<(i32, i32)> {
    use core_graphics::event::CGEvent;
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

    let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState).ok()?;
    let event = CGEvent::new(source).ok()?;
    let loc = event.location();
    let factor = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    Some(((loc.x * factor).round() as i32, (loc.y * factor).round() as i32))
}

#[cfg(target_os = "linux")]
fn cursor_position(_scale: f64) -> Option<(i32, i32)> {
    use std::cell::RefCell;

    struct X11Cursor {
        xlib: x11_dl::xlib::Xlib,
        display: *mut x11_dl::xlib::Display,
        root: x11_dl::xlib::Window,
    }

    impl Drop for X11Cursor {
        fn drop(&mut self) {
            if !self.display.is_null() {
                unsafe {
                    (self.xlib.XCloseDisplay)(self.display);
                }
            }
        }
    }

    thread_local! {
        static X11: RefCell<Option<Option<X11Cursor>>> = const { RefCell::new(None) };
    }

    X11.with(|slot| {
        let mut slot = slot.borrow_mut();
        let cursor = slot.get_or_insert_with(|| {
            let xlib = x11_dl::xlib::Xlib::open().ok()?;
            let display = unsafe { (xlib.XOpenDisplay)(std::ptr::null()) };
            if display.is_null() {
                return None;
            }
            let root = unsafe { (xlib.XDefaultRootWindow)(display) };
            Some(X11Cursor {
                xlib,
                display,
                root,
            })
        });
        let ctx = cursor.as_ref()?;
        let mut root_ret = 0;
        let mut child_ret = 0;
        let mut root_x = 0;
        let mut root_y = 0;
        let mut win_x = 0;
        let mut win_y = 0;
        let mut mask = 0;
        let ok = unsafe {
            (ctx.xlib.XQueryPointer)(
                ctx.display,
                ctx.root,
                &mut root_ret,
                &mut child_ret,
                &mut root_x,
                &mut root_y,
                &mut win_x,
                &mut win_y,
                &mut mask,
            )
        };
        (ok != 0).then_some((root_x, root_y))
    })
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
fn cursor_position(_scale: f64) -> Option<(i32, i32)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitized_rejects_empty_or_non_finite_rects() {
        let valid = HoverRect {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 50.0,
        };
        assert_eq!(valid.sanitized(), Some(valid));
        assert_eq!(
            HoverRect {
                width: 0.0,
                ..valid
            }
            .sanitized(),
            None
        );
        assert_eq!(
            HoverRect {
                x: f64::NAN,
                ..valid
            }
            .sanitized(),
            None
        );
    }

    #[test]
    fn contains_is_inclusive_on_edges() {
        let rect = HoverRect {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 40.0,
        };
        assert!(rect.contains(10.0, 20.0));
        assert!(rect.contains(110.0, 60.0));
        assert!(!rect.contains(9.9, 20.0));
        assert!(!rect.contains(10.0, 60.1));
    }

    #[test]
    fn alpha_ramps_from_zero_to_full() {
        assert_eq!(alpha(0), 0);
        assert_eq!(alpha(FADE_STEPS), 255);
    }
}
