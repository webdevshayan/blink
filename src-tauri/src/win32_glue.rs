//! Win32 hardening for the visual layer (spec §6.5, §6.6, §2.4).
//!
//! Small, cfg-gated glue on top of the v0.2.0 shell: the overlay never
//! steals focus (`WS_EX_NOACTIVATE`), fullscreen foreground apps hide the
//! Orb (SetWinEventHook), and Phase-2 window-collision mode can enumerate
//! visible top-level window rects. Everything degrades to a no-op on
//! non-Windows hosts so the shell stays cross-platform-compilable.

/// `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` on the overlay (and panel) so the
/// visual layer never takes focus and never appears in alt-tab (§6.5).
pub fn harden_window(win: &tauri::WebviewWindow) {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        };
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
    #[cfg(not(windows))]
    {
        let _ = win;
    }
}

/// Fullscreen foreground watcher (§6.6): when the foreground window exactly
/// covers a monitor, broadcast `overlay:fullscreen` so the UI hides the Orb
/// and pauses annotations there.
pub fn start_fullscreen_watcher(app: tauri::AppHandle) {
    #[cfg(windows)]
    {
        use tauri::Emitter;
        use windows::Win32::Foundation::HMODULE;
        use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, GetForegroundWindow, GetWindowRect, TranslateMessage,
            EVENT_SYSTEM_FOREGROUND, MSG, WINEVENT_OUTOFCONTEXT,
        };
        use windows::Win32::Foundation::HWND;

        static APP_HANDLE: std::sync::OnceLock<tauri::AppHandle> = std::sync::OnceLock::new();
        let _ = APP_HANDLE.set(app);

        std::thread::spawn(move || unsafe {
            let _hook = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                HMODULE::default(),
                Some(fullscreen_hook),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        });

        unsafe extern "system" fn fullscreen_hook(
            _hook: HWINEVENTHOOK,
            _event: u32,
            hwnd: windows::Win32::Foundation::HWND,
            _object: i32,
            _child: i32,
            _thread: u32,
            _time: u32,
        ) {
            use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
            use windows::Win32::Foundation::RECT;

            let Some(app) = APP_HANDLE.get() else { return };
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err() {
                return;
            }
            let Ok(monitors) = app.available_monitors() else { return };
            // Fullscreen iff the foreground window exactly covers a monitor (§6.6).
            let fullscreen_on = monitors.iter().position(|m| {
                let p = m.position();
                let s = m.size();
                rect.left == p.x
                    && rect.top == p.y
                    && rect.right == p.x + s.width as i32
                    && rect.bottom == p.y + s.height as i32
            });
            for (i, _) in monitors.iter().enumerate() {
                let active = fullscreen_on == Some(i);
                let _ = app.emit(
                    blink_overlay::events::EV_OVERLAY_FULLSCREEN,
                    blink_overlay::events::OverlayFullscreen { monitor: i, active },
                );
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = app;
    }
}

/// Visible, non-minimized top-level window rects (virtual physical px) for
/// the Phase-2 window-collision mode (§2.4). Platform-neutral
/// `[left, top, right, bottom]` so callers stay cfg-free.
pub fn top_level_window_rects() -> Vec<[i32; 4]> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{BOOL, LPARAM, RECT};
        use windows::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetWindowRect, IsIconic, IsWindowVisible,
        };

        unsafe extern "system" fn enum_window_cb(hwnd: windows::Win32::Foundation::HWND, lparam: LPARAM) -> BOOL {
            let out = &mut *(lparam.0 as *mut Vec<[i32; 4]>);
            if IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
                let mut r = RECT::default();
                if GetWindowRect(hwnd, &mut r).is_ok() {
                    let w = r.right - r.left;
                    let h = r.bottom - r.top;
                    if w > 40 && h > 40 {
                        out.push([r.left, r.top, r.right, r.bottom]);
                    }
                }
            }
            true.into()
        }

        let mut out: Vec<[i32; 4]> = Vec::new();
        unsafe {
            let _ = EnumWindows(Some(enum_window_cb), LPARAM(&mut out as *mut Vec<[i32; 4]> as isize));
        }
        out
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}
