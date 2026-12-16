//! Windows glue for the overlay layer (spec §6).
//!
//! Architecture (§6.2 Option A): one full-screen transparent overlay window
//! per monitor hosts BOTH the annotation canvas and the Orb as DOM elements —
//! GPU-composited movement, no OS window moves during physics.
//!
//! - Windows are `transparent + decorations:false + always_on_top +
//!   skip_taskbar + focused:false`, plus `WS_EX_NOACTIVATE` so they never
//!   steal focus (§6.5).
//! - The whole window is registered as click-through
//!   (`set_ignore_cursor_events(true)`); a 60 Hz poller flips hit-testing on
//!   only when the cursor is over the Orb (or while dragging). This is the
//!   Windows-correct realization of "pointer-events: auto only on the Orb
//!   element" from §6.2 — `WS_EX_TRANSPARENT` wins over DOM hit-testing, so
//!   the toggle must happen at the OS boundary.
//! - Fullscreen foreground detection via `SetWinEventHook` (§6.6).
//! - Monitor changes are detected by a lightweight poller; orphaned overlays
//!   are closed, missing ones spawned, and the Orb is clamped back to the
//!   primary monitor (§2.5, §6.3).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use tauri::{AppHandle, Emitter, Manager, Position, Size, WebviewUrl, WebviewWindow};
use windows::Win32::Foundation::{BOOL, HMODULE, HWND, LPARAM, POINT, RECT};
// SetWinEventHook + HWINEVENTHOOK live behind Win32_UI_Accessibility in windows 0.58.
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EnumWindows, GetMessageW, GetCursorPos, GetWindowLongPtrW, GetWindowRect,
    IsIconic, IsWindowVisible, SetWindowLongPtrW, TranslateMessage, EVENT_SYSTEM_FOREGROUND,
    GWL_EXSTYLE, MSG, WINEVENT_OUTOFCONTEXT, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

pub struct OverlayManager;

static ORB_HITBOXES: OnceLock<Mutex<HashMap<String, [f64; 4]>>> = OnceLock::new();
static DRAGGING: AtomicBool = AtomicBool::new(false);
static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();

impl OverlayManager {
    /// Register the app handle for hook callbacks.
    pub fn register(app: &AppHandle) {
        let _ = APP_HANDLE.set(app.clone());
    }

    /// Create one overlay window per connected monitor (§6.1–6.3).
    pub fn spawn(app: &AppHandle) -> tauri::Result<Vec<WebviewWindow>> {
        Self::register(app);
        let monitors = app.available_monitors()?;
        let mut created = Vec::new();
        for (i, m) in monitors.iter().enumerate() {
            if let Some(win) = Self::spawn_single(app, i, m)? {
                created.push(win);
            }
        }
        Ok(created)
    }

    pub fn spawn_single(
        app: &AppHandle,
        index: usize,
        monitor: &tauri::Monitor,
    ) -> tauri::Result<Option<WebviewWindow>> {
        let label = overlay_label(index);
        if app.get_webview_window(&label).is_some() {
            return Ok(None);
        }
        let pos = monitor.position();
        let size = monitor.size();
        let sf = monitor.scale_factor();
        let win = tauri::WebviewWindowBuilder::new(
            app,
            &label,
            WebviewUrl::App(format!("overlay.html?monitor={index}").into()),
        )
        .title("blink-overlay")
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(false) // never steals focus on creation (§6.5)
        .shadow(false)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .position(pos.x as f64 / sf, pos.y as f64 / sf)
        .inner_size(size.width as f64 / sf, size.height as f64 / sf)
        .build()?;
        // Exact physical placement (logical rounding drifts on mixed-DPI, §6.4).
        let _ = win.set_position(Position::Physical(tauri::PhysicalPosition::new(pos.x, pos.y)));
        let _ = win.set_size(Size::Physical(tauri::PhysicalSize::new(
            size.width, size.height,
        )));
        // Start fully click-through; the hitbox poller flips it per cursor.
        let _ = win.set_ignore_cursor_events(true);
        apply_noactivate(&win);
        Ok(Some(win))
    }

    /// Labels of every live overlay window.
    pub fn labels(app: &AppHandle) -> Vec<String> {
        app.webview_windows()
            .keys()
            .filter(|l| l.starts_with("overlay-"))
            .cloned()
            .collect()
    }

    /// Called by `orb_grabbed` / `orb_released` commands (§3.3 yield rule).
    pub fn set_dragging(dragging: bool) {
        DRAGGING.store(dragging, Ordering::Relaxed);
    }

    /// The Orb element reports its rect (monitor-local logical px) so the
    /// poller knows where the only hittable island is.
    pub fn update_hitbox(monitor: usize, x: f64, y: f64, size_px: f64) {
        let map = ORB_HITBOXES.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(mut m) = map.lock() {
            m.insert(overlay_label(monitor), [x, y, x + size_px, y + size_px]);
        }
    }

    /// 60 Hz cursor poller: hit-testing on only over the Orb (§6.1/§6.2).
    pub fn start_hitbox_poller(app: &AppHandle) {
        Self::register(app);
        let handle = app.clone();
        std::thread::spawn(move || unsafe {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(16));
                let mut cursor = POINT { x: 0, y: 0 };
                if GetCursorPos(&mut cursor).is_err() {
                    continue;
                }
                let dragging = DRAGGING.load(Ordering::Relaxed);
                let map = ORB_HITBOXES.get_or_init(|| Mutex::new(HashMap::new()));
                let Ok(hitboxes) = map.lock() else { continue };
                for label in OverlayManager::labels(&handle) {
                    let Some(win) = handle.get_webview_window(&label) else { continue };
                    let enabled = match hitboxes.get(&label) {
                        Some(&[_min_x, _min_y, _max_x, _max_y]) if dragging => true,
                        Some(&[min_x, min_y, max_x, max_y]) => {
                            let local = cursor_to_local(&win, cursor);
                            local.0 >= min_x
                                && local.0 <= max_x
                                && local.1 >= min_y
                                && local.1 <= max_y
                        }
                        None => false,
                    };
                    let _ = win.set_ignore_cursor_events(!enabled);
                }
            }
        });
    }

    /// Foreground-fullscreen watcher (§6.6) + monitor-change watcher (§6.3).
    pub fn start_watchers(app: &AppHandle) {
        Self::register(app);
        Self::start_foreground_hook();
        Self::start_monitor_watcher(app);
    }

    fn start_foreground_hook() {
        std::thread::spawn(move || unsafe {
            // fullscreen state: monitor index the last foreground check resolved to
            let _hook = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                HMODULE::default(),
                Some(foreground_hook),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
    }

    fn start_monitor_watcher(app: &AppHandle) {
        let handle = app.clone();
        std::thread::spawn(move || {
            let mut last = monitor_signature(&handle);
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3));
                let now = monitor_signature(&handle);
                if now != last {
                    last = now;
                    let _ = recheck_monitors(&handle);
                }
            }
        });
    }
}

pub fn overlay_label(index: usize) -> String {
    format!("overlay-{index}")
}

/// Convert a virtual-desktop physical cursor point into a window's local
/// logical coordinates (§6.4 DPI rule).
pub fn cursor_to_local(win: &WebviewWindow, cursor: POINT) -> (f64, f64) {
    let sf = win.scale_factor().unwrap_or(1.0);
    let pos = win.outer_position().unwrap_or(tauri::PhysicalPosition::new(0, 0));
    (
        (cursor.x as f64 - pos.x as f64) / sf,
        (cursor.y as f64 - pos.y as f64) / sf,
    )
}

/// `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` — the overlay never takes focus and
/// never appears in alt-tab (§6.5).
pub fn apply_noactivate(win: &WebviewWindow) {
    if let Ok(hwnd) = win.hwnd() {
        let hwnd = HWND(hwnd.0);
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(
                hwnd,
                GWL_EXSTYLE,
                style | WS_EX_NOACTIVATE.0 as isize | WS_EX_TOOLWINDOW.0 as isize,
            );
        }
    }
}

fn monitor_signature(app: &AppHandle) -> Vec<(i32, i32, u32, u32)> {
    app.available_monitors()
        .map(|ms| {
            ms.iter()
                .map(|m| (m.position().x, m.position().y, m.size().width, m.size().height))
                .collect()
        })
        .unwrap_or_default()
}

/// Close orphaned overlays, spawn missing ones, notify the runtime to clamp
/// the Orb back onto a valid monitor (§2.5, §6.3).
pub fn recheck_monitors(app: &AppHandle) -> tauri::Result<()> {
    let monitors = app.available_monitors()?;
    let wanted: Vec<String> = (0..monitors.len()).map(overlay_label).collect();
    for label in OverlayManager::labels(app) {
        if !wanted.contains(&label) {
            if let Some(win) = app.get_webview_window(&label) {
                let _ = win.close();
            }
        }
    }
    for (i, m) in monitors.iter().enumerate() {
        let _ = OverlayManager::spawn_single(app, i, m)?;
    }
    let _ = app.emit("blink:monitors-changed", monitors.len());
    Ok(())
}

unsafe extern "system" fn foreground_hook(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    let Some(app) = APP_HANDLE.get() else { return };
    let mut rect = RECT::default();
    if GetWindowRect(hwnd, &mut rect).is_err() {
        return;
    }
    let monitors = match app.available_monitors() {
        Ok(ms) => ms,
        Err(_) => return,
    };
    // Fullscreen iff the foreground window exactly covers a monitor (§6.6).
    let fullscreen_on = monitors.iter().position(|m| {
        let p = m.position();
        let s = m.size();
        rect.left == p.x && rect.top == p.y && rect.right == p.x + s.width as i32 && rect.bottom == p.y + s.height as i32
    });
    for (i, _) in monitors.iter().enumerate() {
        let active = fullscreen_on == Some(i);
        let _ = app.emit(
            crate::events::EV_OVERLAY_FULLSCREEN,
            crate::events::OverlayFullscreen { monitor: i, active },
        );
    }
}

/// Visible, non-minimized top-level window rects (virtual physical px) for the
/// Phase-2 window-collision mode (§2.4).
pub fn top_level_window_rects() -> Vec<RECT> {
    let mut out: Vec<RECT> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(enum_window_cb), LPARAM(&mut out as *mut Vec<RECT> as isize));
    }
    out
}

unsafe extern "system" fn enum_window_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let out = &mut *(lparam.0 as *mut Vec<RECT>);
    if IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_ok() {
            let w = r.right - r.left;
            let h = r.bottom - r.top;
            if w > 40 && h > 40 {
                out.push(r);
            }
        }
    }
    true.into()
}
