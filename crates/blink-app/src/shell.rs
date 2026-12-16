//! Native Windows shell (spec §6) — no Tauri, no WebView2, no GPU stack.
//!
//! One top-level layered window per monitor (`WS_EX_LAYERED` +
//! `UpdateLayeredWindow` presenting a premultiplied BGRA surface from
//! [`crate::paint`]) hosts the annotation canvas and the Orb. The window is
//! click-through (`WS_EX_TRANSPARENT`) except when the cursor is over the
//! Orb, while the user drags it, or while the Right-Alt draw lane is held —
//! flipped at the OS boundary exactly like §6.2 requires.
//!
//! Global capture is native, no bridge:
//! - `WH_KEYBOARD_LL` for the user lanes (Right-Alt hold = freehand draw,
//!   Ctrl+Shift+Backspace = clear user marks, Escape = cancel stroke).
//! - `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)` pauses annotation clocks
//!   while a fullscreen app covers a monitor (§6.6).
//! - A 3 s monitor watcher keeps one overlay per connected display and
//!   clamps the Orb back onto a valid screen (§2.5, §6.3).
//!
//! The agent drives the Orb through the loopback JSON server
//! ([`crate::ipc`]) — the same tool schema the old Tauri commands exposed.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDCW, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplayMonitors,
    GetDC, GetDeviceCaps, GetMonitorInfoW, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, BI_RGB, DIB_RGB_COLORS, HDC, HBITMAP, HMONITOR,
    LOGPIXELSX, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_BACK, VK_CONTROL, VK_ESCAPE, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging as wm;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows,
    GetMessageW, GetCursorPos, GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindowVisible,
    PostMessageW, PostQuitMessage, RegisterClassExW, SetTimer, SetWindowLongPtrW, SetWindowPos,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, CW_USEDEFAULT, EVENT_SYSTEM_FOREGROUND,
    GWL_EXSTYLE, HHOOK, HMENU, KBDLLHOOKSTRUCT, MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SW_HIDE, SW_SHOWNOACTIVATE, WH_KEYBOARD_LL, WM_APP, WM_COMMAND, WM_KEYDOWN, WM_LBUTTONDOWN,
    ULW_ALPHA, UpdateLayeredWindow, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONUP, WM_TIMER,
    WINEVENT_OUTOFCONTEXT, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_OVERLAPPEDWINDOW, WS_POPUP,
};

use blink_annotate::{Annotation, Color, DEFAULT_INK, DEFAULT_STROKE_WIDTH};
use blink_orb::state::OrbState;
use blink_overlay::orb_physics::{PhysicsState, Rect, VelocitySampler};

use crate::ipc;
use crate::paint::{Rgba, Surface};
use crate::runtime::{Event, MonitorInfo, OrbRuntime, Shared};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

const CLASS_OVERLAY: &[u16] = &w("blink-overlay");
const CLASS_SETTINGS: &[u16] = &w("blink-settings");
const RENDER_TIMER_ID: usize = 1;
const HITBOX_TIMER_ID: usize = 2;
const RIPPLE_MAX_MS: f32 = 600.0;
const VK_RMENU: i32 = 0xA5;
const WM_SYSKEYDOWN: usize = 260;

const IDC_SIZE_MINUS: isize = 101;
const IDC_SIZE_PLUS: isize = 102;
const IDC_COLLISION: isize = 103;
const IDC_RESET: isize = 104;
const IDC_HIDE: isize = 105;
const IDC_EXIT: isize = 106;

/// ASCII literals only; NUL-terminated for PCWSTR.
const fn w(s: &str) -> [u16; 64] {
    let mut out = [0u16; 64];
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && i < 63 {
        out[i] = bytes[i] as u16;
        i += 1;
    }
    out
}

// ---------------------------------------------------------------------------
// Shared shell state (WndProc + hook threads all reach this)
// ---------------------------------------------------------------------------

// SAFETY: ShellCtx carries raw win32 window handles; that is inherent to a
// shell. The message pump owns the windows, the hook threads only flip
// window styles and post messages — all legal cross-thread win32 calls.
unsafe impl Send for ShellCtx {}

static SHELL: OnceLock<Mutex<ShellCtx>> = OnceLock::new();
static RIGHT_ALT_HELD: AtomicBool = AtomicBool::new(false);
static FULLSCREEN_PAUSE: AtomicBool = AtomicBool::new(false);
static DRAGGING: AtomicBool = AtomicBool::new(false);

struct Overlay {
    hwnd: HWND,
    monitor: MonitorInfo,
    dc_mem: HDC,
    hbm: HBITMAP,
    /// Address of the DIB bits (usize so ShellCtx stays Send for the Mutex).
    bits_addr: usize,
    surface: Surface,
}

#[derive(Clone)]
struct Tween {
    from: (f64, f64),
    to: (f64, f64),
    start: Instant,
    t_ms: u32,
    generation: u64,
}

struct Ripple {
    monitor: usize,
    x: f32,
    y: f32,
    age_ms: f32,
}

struct Stroke {
    monitor: usize,
    points: Vec<(f64, f64)>, // monitor-local logical px
}

struct ShellCtx {
    shared: Shared,
    paint_rx: Receiver<Event>,
    overlays: Vec<Overlay>,
    tween: Option<Tween>,
    ripples: Vec<Ripple>,
    stroke: Option<Stroke>,
    sampler: VelocitySampler,
    last_sample: Instant,
    drag_offset: (f64, f64),
    last_frame: Instant,
    state: OrbState,
    settings: Option<HWND>,
    last_obstacle_scan: Instant,
}

// ---------------------------------------------------------------------------
// Entry
// ---------------------------------------------------------------------------

pub fn run() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let shared: Shared = Arc::new(Mutex::new(OrbRuntime::load(&config_file())));

    let (paint_tx, paint_rx) = channel();
    {
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || {
            if let Err(e) = ipc::serve(shared, paint_tx, ipc::DEFAULT_PORT) {
                eprintln!("blink: control server failed on 127.0.0.1:{}: {e}", ipc::DEFAULT_PORT);
            }
        });
    }
    std::thread::spawn(keyboard_hook_thread);
    std::thread::spawn(foreground_hook_thread);
    {
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || monitor_watcher_thread(&shared));
    }

    let ctx = ShellCtx {
        shared,
        paint_rx,
        overlays: Vec::new(),
        tween: None,
        ripples: Vec::new(),
        stroke: None,
        sampler: VelocitySampler::new(80.0),
        last_sample: Instant::now(),
        drag_offset: (0.0, 0.0),
        last_frame: Instant::now(),
        state: OrbState::Idle,
        settings: None,
        last_obstacle_scan: Instant::now() - std::time::Duration::from_secs(10),
    };
    let _ = SHELL.set(Mutex::new(ctx));

    unsafe {
        register_classes();
        {
            let mut ctx = SHELL.get().unwrap().lock().unwrap();
            ctx.sync_monitors();
            let timer_hwnd = ctx
                .overlays
                .first()
                .map(|o| o.hwnd)
                .unwrap_or(HWND::default());
            SetTimer(timer_hwnd, RENDER_TIMER_ID, 16, None);
            SetTimer(timer_hwnd, HITBOX_TIMER_ID, 40, None);
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    if let Some(ctx) = SHELL.get() {
        if let Ok(ctx) = ctx.lock() {
            ctx.shared.lock().unwrap().persist();
        }
    }
}

fn config_file() -> PathBuf {
    let dir = std::env::var("APPDATA")
        .map(|d| PathBuf::from(d).join("blink"))
        .unwrap_or_else(|_| std::env::temp_dir().join("blink"));
    let _ = std::fs::create_dir_all(&dir);
    dir.join("config.toml")
}


unsafe fn register_classes() {
    let overlay = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(overlay_wndproc),
        lpszClassName: PCWSTR(CLASS_OVERLAY.as_ptr()),
        ..Default::default()
    };
    RegisterClassExW(&overlay);
    let settings = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(settings_wndproc),
        lpszClassName: PCWSTR(CLASS_SETTINGS.as_ptr()),
        ..Default::default()
    };
    RegisterClassExW(&settings);
}

// ---------------------------------------------------------------------------
// Monitors → layered overlay windows
// ---------------------------------------------------------------------------

impl ShellCtx {
    unsafe fn sync_monitors(&mut self) {
        let mut raw: Vec<(HMONITOR, RECT)> = Vec::new();
        EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(monitor_enum_cb),
            LPARAM(&mut raw as *mut Vec<(HMONITOR, RECT)> as isize),
        );
        let mut infos: Vec<MonitorInfo> = Vec::new();
        for (hmon, rect) in &raw {
            infos.push(MonitorInfo {
                index: 0,
                x: rect.left as f64,
                y: rect.top as f64,
                w: (rect.right - rect.left) as f64,
                h: (rect.bottom - rect.top) as f64,
                scale: monitor_scale(*hmon),
            });
        }
        infos.sort_by_key(|m| (m.x as i32, m.y as i32));
        // Close orphaned overlays; open missing ones (§6.3).
        self.overlays.retain(|o| {
            infos.iter().any(|m| m.x == o.monitor.x && m.y == o.monitor.y) || {
                let _ = DestroyWindow(o.hwnd);
                false
            }
        });
        for m in &infos {
            if !self.overlays.iter().any(|o| o.monitor.x == m.x && o.monitor.y == m.y) {
                if let Some(o) = self.create_overlay(m) {
                    self.overlays.push(o);
                }
            }
        }
        for (i, o) in self.overlays.iter_mut().enumerate() {
            o.monitor.index = i;
        }
        let infos = self.overlays.iter().map(|o| o.monitor).collect();
        self.shared.lock().unwrap().set_monitors(infos);
    }

    unsafe fn create_overlay(&self, m: &MonitorInfo) -> Option<Overlay> {
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            PCWSTR(CLASS_OVERLAY.as_ptr()),
            PCWSTR(w("blink-overlay").as_ptr()),
            WS_POPUP,
            m.x as i32,
            m.y as i32,
            m.w as i32,
            m.h as i32,
            HWND::default(),
            HMENU::default(),
            HINSTANCE::default(),
            None,
        )
        .ok()?;
        let wpx = m.w as usize;
        let hpx = m.h as usize;
        let (dc_mem, hbm, bits_addr) = make_surface_dc(wpx, hpx)?;
        let surface = Surface::new(wpx, hpx);
        let _ = SetWindowPos(hwnd, wm::HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        let _ = wm::ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        Some(Overlay { hwnd, monitor: *m, dc_mem, hbm, bits_addr, surface })
    }

    fn overlay_at_cursor(&self, cursor: POINT) -> Option<(&Overlay, f64, f64)> {
        let o = self.overlays.iter().find(|o| {
            let (x, y) = (cursor.x as f64, cursor.y as f64);
            x >= o.monitor.x && x < o.monitor.x + o.monitor.w && y >= o.monitor.y && y < o.monitor.y + o.monitor.h
        })?;
        let px = (cursor.x as f64 - o.monitor.x) / o.monitor.scale;
        let py = (cursor.y as f64 - o.monitor.y) / o.monitor.scale;
        Some((o, px, py))
    }
}

unsafe extern "system" fn monitor_enum_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    rect: *mut RECT,
    lparam: LPARAM,
) -> windows::Win32::Foundation::BOOL {
    let out = &mut *(lparam.0 as *mut Vec<(HMONITOR, RECT)>);
    out.push((hmon, rect.read()));
    true.into()
}

unsafe fn monitor_scale(hmon: HMONITOR) -> f64 {
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(hmon, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
        let name = &mi.szDevice;
        let dc = CreateDCW(PCWSTR(name.as_ptr()), PCWSTR(name.as_ptr()), None, None);
        if !dc.is_invalid() {
            let dpi = GetDeviceCaps(dc, LOGPIXELSX);
            let _ = DeleteDC(dc);
            return (dpi.max(96) as f64) / 96.0;
        }
    }
    1.0
}

/// A premultiplied-BGRA DIB ready for UpdateLayeredWindow presentation.
unsafe fn make_surface_dc(w: usize, h: usize) -> Option<(HDC, HBITMAP, usize)> {
    let hdc = GetDC(HWND::default());
    let dc_mem = CreateCompatibleDC(hdc);
    let _ = ReleaseDC(HWND::default(), hdc);
    let mut header = windows::Win32::Graphics::Gdi::BITMAPINFO::default();
    header.bmiHeader.biSize = std::mem::size_of::<windows::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32;
    header.bmiHeader.biWidth = w as i32;
    header.bmiHeader.biHeight = -(h as i32); // top-down rows
    header.bmiHeader.biPlanes = 1;
    header.bmiHeader.biBitCount = 32;
    header.bmiHeader.biCompression = BI_RGB.0;
    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    let hbm = CreateDIBSection(dc_mem, &header, DIB_RGB_COLORS, &mut bits, windows::Win32::Foundation::HANDLE::default(), 0).ok()?;
    SelectObject(dc_mem, hbm);
    Some((dc_mem, hbm, bits as usize))
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

impl ShellCtx {
    fn render_all(&mut self) {
        let now = Instant::now();
        let dt_ms = (now - self.last_frame).as_secs_f64() * 1000.0;
        self.last_frame = now;

        // 1. Drain IPC paint events.
        while let Ok(ev) = self.paint_rx.try_recv() {
            match ev {
                Event::Ripple { monitor, x, y } => {
                    self.ripples.push(Ripple { monitor, x: x as f32, y: y as f32, age_ms: 0.0 });
                }
                Event::OrbState(p) => self.state = p.state,
            }
        }

        let mut tween_done: Option<u64> = None;
        {
            let mut rt = self.shared.lock().unwrap();
            rt.tick(dt_ms);
            if rt.window_collision && self.last_obstacle_scan.elapsed().as_secs_f32() > 1.0 {
                self.last_obstacle_scan = now;
                refresh_obstacles(&mut rt);
            }
            // Agent tween (§3.1): interpolate, confirm ownership at the end.
            if let Some(t) = self.tween.clone() {
                let elapsed = (now - t.start).as_secs_f32() * 1000.0;
                let k = (elapsed / t.t_ms.max(1) as f32).min(1.0);
                let x = t.from.0 + (t.to.0 - t.from.0) * k as f64;
                let y = t.from.1 + (t.to.1 - t.from.1) * k as f64;
                rt.orb_pos = (x, y);
                rt.config.orb.x = x;
                rt.config.orb.y = y;
                if k >= 1.0 {
                    rt.ownership.apply_agent_move(t.generation);
                    tween_done = Some(t.generation);
                }
            }
        }
        if tween_done.is_some() {
            self.tween = None;
        }

        let paused = FULLSCREEN_PAUSE.load(Ordering::Relaxed);
        let mut orb_hit: Option<(usize, f64, f64, f64)> = None;

        {
            let rt = self.shared.lock().unwrap();
            for (i, o) in self.overlays.iter_mut().enumerate() {
                let s = &mut o.surface;
                s.clear();
                // Annotations live in virtual-desktop physical px (§6.4);
                // convert into this monitor's physical pixel space.
                for inst in rt.store.items() {
                    let alpha = if paused { 0.0 } else { inst.alpha() };
                    if alpha <= 0.01 {
                        continue;
                    }
                    let color = annotation_color(&inst.primitive, alpha);
                    paint_primitive(s, &inst.primitive, &o.monitor, color);
                }
                if let Some(st) = &self.stroke {
                    if st.monitor == i && !paused {
                        let pts: Vec<(f32, f32)> = st
                            .points
                            .iter()
                            .map(|(x, y)| ((*x) * o.monitor.scale, (*y) * o.monitor.scale))
                            .map(|(x, y)| (x as f32, y as f32))
                            .collect();
                        s.stroke_path(&pts, (4.0 * o.monitor.scale as f64) as f32, Rgba::new(0xFA, 0xCC, 0x15, 220));
                    }
                }
                for r in &self.ripples {
                    if r.monitor != i {
                        continue;
                    }
                    let t = (r.age_ms / RIPPLE_MAX_MS).min(1.0);
                    let radius = 12.0 + 34.0 * t;
                    let a = ((1.0 - t) * 200.0) as u8;
                    s.ring(
                        r.x * (o.monitor.scale as f32),
                        r.y * (o.monitor.scale as f32),
                        radius,
                        (3.0 * o.monitor.scale as f64) as f32,
                        Rgba::new(255, 255, 255, a),
                    );
                }
                if rt.current_monitor == i && !paused {
                    let (lx, ly) = o.monitor.to_local(rt.orb_pos.0, rt.orb_pos.1);
                    let cx = (lx * o.monitor.scale) as f32;
                    let cy = (ly * o.monitor.scale) as f32;
                    let radius = (rt.config.orb.size_px * o.monitor.scale) as f32 / 2.0;
                    let base = state_color(self.state);
                    s.fill_circle(cx, cy, radius + 4.0, Rgba::new(base.r, base.g, base.b, 60));
                    s.fill_circle(cx, cy, radius, base);
                    s.ring(cx, cy, radius * 0.62, 3.0 * o.monitor.scale as f32, Rgba::new(255, 255, 255, 230));
                    if self.state == OrbState::Acting {
                        s.ring(cx, cy, radius + 6.0, 2.0, Rgba::new(base.r, base.g, base.b, 160));
                    }
                    orb_hit = Some((i, lx, ly, rt.config.orb.size_px));
                }
            }
        }

        for r in &mut self.ripples {
            r.age_ms += dt_ms as f32;
        }
        self.ripples.retain(|r| r.age_ms < RIPPLE_MAX_MS);

        unsafe {
            for o in self.overlays.iter() {
                present(o);
            }
        }
        if let Some((i, x, y, size)) = orb_hit {
            self.shared.lock().unwrap().update_hitbox(i, x, y, size);
        }
    }

    fn _unused_refresh(&self) {}
}

fn refresh_obstacles(rt: &mut OrbRuntime) {
    unsafe {
        let rects = unsafe { top_level_window_rects() };
        let Some(m) = rt.monitors.get(rt.current_monitor) else { return };
        let mut out = Vec::new();
        for r in rects {
            let min_x = ((r.left as f64) - m.x).max(0.0) / m.scale;
            let min_y = ((r.top as f64) - m.y).max(0.0) / m.scale;
            let max_x = ((r.right as f64) - m.x).min(m.w) / m.scale;
            let max_y = ((r.bottom as f64) - m.y).min(m.h) / m.scale;
            if max_x - min_x > 8.0 && max_y - min_y > 8.0 {
                out.push(Rect::new(min_x, min_y, max_x, max_y));
            }
        }
        rt.obstacles = out;
    }
}

unsafe fn present(o: &Overlay) {
    let len = o.surface.pixels.len();
    let dst = o.bits_addr as *mut u32;
    std::ptr::copy_nonoverlapping(o.surface.pixels.as_ptr(), dst, len);
    let hdc_dst = GetDC(o.hwnd);
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let size = SIZE { cx: o.surface.width as i32, cy: o.surface.height as i32 };
    let _ = UpdateLayeredWindow(
        o.hwnd,
        hdc_dst,
        Some(&POINT { x: o.monitor.x as i32, y: o.monitor.y as i32 }),
        Some(&size),
        o.dc_mem,
        Some(&POINT { x: 0, y: 0 }),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    );
    let _ = ReleaseDC(o.hwnd, hdc_dst);
}

// ---------------------------------------------------------------------------
// Window procedure
// ---------------------------------------------------------------------------

unsafe extern "system" fn overlay_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let Some(ctx) = SHELL.get() else { return DefWindowProcW(hwnd, msg, wparam, lparam) };
    let mut ctx = match ctx.lock() {
        Ok(c) => c,
        Err(_) => return DefWindowProcW(hwnd, msg, wparam, lparam),
    };
    match msg {
        WM_TIMER => match wparam.0 {
            RENDER_TIMER_ID => ctx.render_all(),
            HITBOX_TIMER_ID => ctx.hitbox_step(),
            _ => {}
        },
        WM_APP => unsafe { ctx.sync_monitors() },
        WM_MOUSEMOVE => {
            let mut cursor = POINT::default();
            let _ = GetCursorPos(&mut cursor);
            if DRAGGING.load(Ordering::Relaxed) {
                ctx.drag_to(cursor);
            } else if ctx.stroke.is_some() && RIGHT_ALT_HELD.load(Ordering::Relaxed) {
                if let Some((o, px, py)) = ctx.overlay_at_cursor(cursor) {
                    let idx = o.monitor.index;
                    let (lx, ly) = (px, py);
                    let stroke = ctx.stroke.as_mut().unwrap();
                    if stroke.monitor == idx {
                        stroke.points.push((lx, ly));
                    }
                }
            }
        }
        WM_LBUTTONDOWN => {
            let mut cursor = POINT::default();
            let _ = GetCursorPos(&mut cursor);
            ctx.begin_grab(cursor);
        }
        WM_LBUTTONUP => ctx.end_grab(),
        WM_RBUTTONUP => ctx.toggle_settings(),
        WM_DESTROY => {}
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }
    LRESULT(0)
}

impl ShellCtx {
    fn cursor_over_orb(&self, cursor: POINT) -> bool {
        let current = self.shared.lock().unwrap().current_monitor;
        let Some(o) = self.overlays.iter().find(|o| o.monitor.index == current) else {
            return false;
        };
        let rt = self.shared.lock().unwrap();
        let (lx, ly) = o.monitor.to_local(rt.orb_pos.0, rt.orb_pos.1);
        let px = (cursor.x as f64 - o.monitor.x) / o.monitor.scale;
        let py = (cursor.y as f64 - o.monitor.y) / o.monitor.scale;
        let half = rt.config.orb.size_px / 2.0 + 6.0;
        (px - lx).abs() <= half && (py - ly).abs() <= half
    }

    fn begin_grab(&mut self, cursor: POINT) {
        if !self.cursor_over_orb(cursor) {
            return;
        }
        let mut rt = self.shared.lock().unwrap();
        let _ = rt.user_grabbed(); // agent yields immediately (§3.3)
        self.tween = None;
        DRAGGING.store(true, Ordering::Relaxed);
        let monitor = rt.current_monitor;
        if let Some(o) = self.overlays.get(monitor) {
            let (lx, ly) = o.monitor.to_local(rt.orb_pos.0, rt.orb_pos.1);
            rt.physics = PhysicsState::new(lx, ly);
            self.drag_offset = (
                (cursor.x as f64 - o.monitor.x) / o.monitor.scale - lx,
                (cursor.y as f64 - o.monitor.y) / o.monitor.scale - ly,
            );
        }
        self.sampler.reset();
        self.last_sample = Instant::now();
    }

    fn drag_to(&mut self, cursor: POINT) {
        let monitor = self.shared.lock().unwrap().current_monitor;
        let Some(o) = self.overlays.get(monitor) else { return };
        let lx = (cursor.x as f64 - o.monitor.x) / o.monitor.scale - self.drag_offset.0;
        let ly = (cursor.y as f64 - o.monitor.y) / o.monitor.scale - self.drag_offset.1;
        let now = Instant::now();
        let dt = (now - self.last_sample).as_secs_f64() * 1000.0;
        self.last_sample = now;
        self.sampler.push(dt, lx, ly);
        let mut rt = self.shared.lock().unwrap();
        rt.physics.x = lx;
        rt.physics.y = ly;
        rt.physics.resting = false;
        rt.physics.vx = 0.0;
        rt.physics.vy = 0.0;
        rt.orb_moved_to(monitor, lx, ly, false);
    }

    fn end_grab(&mut self) {
        if !DRAGGING.load(Ordering::Relaxed) {
            return;
        }
        DRAGGING.store(false, Ordering::Relaxed);
        let mut rt = self.shared.lock().unwrap();
        let (vx, vy) = self.sampler.velocity();
        rt.physics.vx = vx;
        rt.physics.vy = vy;
        rt.physics.resting = !PhysicsState::is_throw(vx, vy, rt.config.orb.throw_threshold);
        rt.user_released();
        if rt.physics.resting {
            rt.persist();
        }
    }

    fn hitbox_step(&mut self) {
        // Cursor over the orb, dragging, or drawing → the overlay takes the
        // mouse; otherwise the OS reads straight through it (§6.1/§6.2).
        let mut cursor = POINT::default();
        let _ = unsafe { GetCursorPos(&mut cursor) };
        let want = DRAGGING.load(Ordering::Relaxed)
            || RIGHT_ALT_HELD.load(Ordering::Relaxed)
            || self.cursor_over_orb(cursor);
        unsafe {
            for o in &self.overlays {
                let cur = GetWindowLongPtrW(o.hwnd, GWL_EXSTYLE);
                let want_style = if want {
                    cur & !(WS_EX_TRANSPARENT.0 as isize)
                } else {
                    cur | (WS_EX_TRANSPARENT.0 as isize)
                };
                if want_style != cur {
                    SetWindowLongPtrW(o.hwnd, GWL_EXSTYLE, want_style);
                }
            }
        }
    }

    fn toggle_settings(&mut self) {
        unsafe {
            if let Some(hwnd) = self.settings {
                let _ = wm::ShowWindow(hwnd, SW_HIDE);
                self.settings = None;
                return;
            }
            let hwnd = CreateWindowExW(
                Default::default(),
                PCWSTR(CLASS_SETTINGS.as_ptr()),
                PCWSTR(w("Blink settings").as_ptr()),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                340,
                220,
                HWND::default(),
                HMENU::default(),
                HINSTANCE::default(),
                None,
            )
            .ok();
            if let Some(hwnd) = hwnd {
                self.make_controls(hwnd);
                let _ = wm::ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                self.settings = Some(hwnd);
            }
        }
    }

    unsafe fn make_controls(&mut self, hwnd: HWND) {
        let mut mk = |label: &str, style: u32, x: i32, y: i32, wid: i32, hgt: i32, id: isize| {
            let _ = CreateWindowExW(
                Default::default(),
                PCWSTR(w("BUTTON").as_ptr()),
                PCWSTR(w(label).as_ptr()),
                wm::WS_CHILD | wm::WS_VISIBLE | WINDOW_STYLE_FROM(style),
                x,
                y,
                wid,
                hgt,
                hwnd,
                HMENU(id as *mut std::ffi::c_void),
                HINSTANCE::default(),
                None,
            );
        };
        mk("-", 0, 16, 16, 28, 26, IDC_SIZE_MINUS);
        mk("+", 0, 52, 16, 28, 26, IDC_SIZE_PLUS);
        mk("Window collision", 2, 96, 16, 210, 26, IDC_COLLISION); // BS_AUTOCHECKBOX
        mk("Reset position", 0, 16, 56, 140, 28, IDC_RESET);
        mk("Hide panel", 0, 168, 56, 138, 28, IDC_HIDE);
        mk("Exit Blink", 0, 16, 96, 290, 28, IDC_EXIT);
    }
}

/// Minimal style plumbing without pulling extra feature modules.
const fn WINDOW_STYLE_FROM(bits: u32) -> windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE {
    windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(bits)
}


// ---------------------------------------------------------------------------
// Settings window proc
// ---------------------------------------------------------------------------

unsafe extern "system" fn settings_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let Some(ctx) = SHELL.get() else { return DefWindowProcW(hwnd, msg, wparam, lparam) };
    let mut ctx = match ctx.lock() {
        Ok(c) => c,
        Err(_) => return DefWindowProcW(hwnd, msg, wparam, lparam),
    };
    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as isize;
            match id {
                IDC_SIZE_MINUS | IDC_SIZE_PLUS => {
                    let mut rt = ctx.shared.lock().unwrap();
                    let delta = if id == IDC_SIZE_PLUS { 6.0 } else { -6.0 };
                    let new = (rt.config.orb.size_px + delta).clamp(28.0, 96.0);
                    let over = blink_orb::config::OrbFeelOverride {
                        size_px: Some(new),
                        ..Default::default()
                    };
                    let _ = rt.cmd_apply_feel(over);
                }
                IDC_COLLISION => {
                    let mut rt = ctx.shared.lock().unwrap();
                    let next = !rt.config.orb.window_collision;
                    rt.cmd_set_window_collision(next);
                }
                IDC_RESET => {
                    let _ = ctx.shared.lock().unwrap().cmd_orb_reset_position();
                }
                IDC_HIDE => {
                    if let Some(h) = ctx.settings.take() {
                        let _ = wm::ShowWindow(h, SW_HIDE);
                    }
                }
                IDC_EXIT => {
                    if let Some(h) = ctx.settings.take() {
                        let _ = wm::ShowWindow(h, SW_HIDE);
                    }
                    PostQuitMessage(0);
                }
                _ => {}
            }
        }
        WM_DESTROY => {}
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }
    LRESULT(0)
}

// ---------------------------------------------------------------------------
// User lanes: global keyboard hook (Right-Alt draw, Ctrl+Shift+Backspace)
// ---------------------------------------------------------------------------

unsafe extern "system" fn ll_keyboard_proc(
    ncode: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if ncode >= 0 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let down = wparam.0 == WM_KEYDOWN as usize || wparam.0 == WM_SYSKEYDOWN;
        if kb.vkCode == VK_RMENU as u32 {
            if down && !RIGHT_ALT_HELD.load(Ordering::Relaxed) {
                RIGHT_ALT_HELD.store(true, Ordering::Relaxed);
                if let Some(ctx) = SHELL.get() {
                    if let Ok(mut ctx) = ctx.lock() {
                        let mut cursor = POINT::default();
                        let _ = GetCursorPos(&mut cursor);
                        let monitor = ctx
                            .overlay_at_cursor(cursor)
                            .map(|(o, _, _)| o.monitor.index)
                            .unwrap_or_else(|| ctx.shared.lock().unwrap().current_monitor);
                        ctx.stroke = Some(Stroke { monitor, points: Vec::new() });
                    }
                }
            } else if !down && RIGHT_ALT_HELD.load(Ordering::Relaxed) {
                RIGHT_ALT_HELD.store(false, Ordering::Relaxed);
                if let Some(ctx) = SHELL.get() {
                    if let Ok(mut ctx) = ctx.lock() {
                        if let Some(st) = ctx.stroke.take() {
                            if st.points.len() >= 2 {
                                ctx.commit_user_stroke(st);
                            }
                        }
                    }
                }
            }
        } else if kb.vkCode == VK_ESCAPE.0 as u32 && RIGHT_ALT_HELD.load(Ordering::Relaxed) {
            if let Some(ctx) = SHELL.get() {
                if let Ok(mut ctx) = ctx.lock() {
                    ctx.stroke = None; // cancel the stroke, keep the lane hot
                }
            }
        } else if kb.vkCode == VK_BACK.0 as u32 {
            let ctrl = GetAsyncKeyState(VK_CONTROL.0 as i32) < 0;
            let shift = GetAsyncKeyState(VK_SHIFT.0 as i32) < 0;
            if ctrl && shift && down {
                if let Some(ctx) = SHELL.get() {
                    if let Ok(ctx) = ctx.lock() {
                        ctx.shared.lock().unwrap().cmd_annotations_clear(None, true);
                    }
                }
            }
        }
    }
    CallNextHookEx(HHOOK::default(), ncode, wparam, lparam)
}

impl ShellCtx {
    fn commit_user_stroke(&mut self, st: Stroke) {
        let Some(o) = self.overlays.get(st.monitor) else { return };
        let m = o.monitor;
        let points: Vec<[f64; 2]> = st
            .points
            .iter()
            .map(|(x, y)| m.to_virtual(*x, *y))
            .map(|(x, y)| [x, y])
            .collect();
        let primitive = Annotation::Freehand {
            points,
            color: Some(Color::rgb(0xFA, 0xCC, 0x15)),
            stroke_width: Some(4.0),
            duration_ms: None,
        };
        let _ = self.shared.lock().unwrap().cmd_annotate(primitive, None, Some(true));
    }
}

fn keyboard_hook_thread() {
    unsafe {
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), HMODULE::default(), 0);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if let Ok(h) = hook {
            let _ = UnhookWindowsHookEx(h);
        }
    }
}

// ---------------------------------------------------------------------------
// Watchers: fullscreen pause + monitor changes
// ---------------------------------------------------------------------------

unsafe extern "system" fn foreground_hook(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    let Some(ctx) = SHELL.get() else { return };
    let Ok(ctx) = ctx.lock() else { return };
    let mut rect = RECT::default();
    if GetWindowRect(hwnd, &mut rect).is_err() {
        return;
    }
    let fullscreen_on = ctx.overlays.iter().position(|o| {
        let m = &o.monitor;
        rect.left == m.x as i32
            && rect.top == m.y as i32
            && rect.right == (m.x + m.w) as i32
            && rect.bottom == (m.y + m.h) as i32
    });
    FULLSCREEN_PAUSE.store(fullscreen_on.is_some(), Ordering::Relaxed);
}

fn foreground_hook_thread() {
    unsafe {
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
    }
}

fn monitor_watcher_thread(_shared: &Shared) {
    let mut last = monitor_signature();
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3));
        let now = monitor_signature();
        if now != last {
            last = now;
            if let Some(ctx) = SHELL.get() {
                if let Ok(ctx) = ctx.lock() {
                    if let Some(o) = ctx.overlays.first() {
                        let _ = unsafe { PostMessageW(o.hwnd, WM_APP, WPARAM(0), LPARAM(0)) };
                    }
                }
            }
        }
    }
}

fn monitor_signature() -> Vec<(i32, i32, i32, i32)> {
    let mut raw: Vec<(HMONITOR, RECT)> = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(monitor_enum_cb),
            LPARAM(&mut raw as *mut Vec<(HMONITOR, RECT)> as isize),
        );
    }
    raw.iter()
        .map(|(_, r)| (r.left, r.top, r.right - r.left, r.bottom - r.top))
        .collect()
}

/// Visible, non-minimized top-level window rects (virtual physical px) for
/// the Phase-2 window-collision mode (§2.4).
unsafe fn top_level_window_rects() -> Vec<RECT> {
    let mut out: Vec<RECT> = Vec::new();
    let _ = EnumWindows(Some(enum_window_cb), LPARAM(&mut out as *mut Vec<RECT> as isize));
    out
}

unsafe extern "system" fn enum_window_cb(hwnd: HWND, lparam: LPARAM) -> windows::Win32::Foundation::BOOL {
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

// ---------------------------------------------------------------------------
// Visual style helpers + primitive painting
// ---------------------------------------------------------------------------

fn state_color(state: OrbState) -> Rgba {
    match state {
        OrbState::Idle => Rgba::new(0x25, 0x63, 0xEB, 235),
        OrbState::Acting => Rgba::new(0xF5, 0x9E, 0x0B, 235),
        OrbState::Listening => Rgba::new(0x8B, 0x5C, 0xF6, 235),
        OrbState::Thinking => Rgba::new(0x14, 0xB8, 0xA6, 235),
        _ => Rgba::new(0x25, 0x63, 0xEB, 235),
    }
}

/// Per-primitive ink: the agent's explicit color wins, else the role default.
fn primitive_color(p: &Annotation) -> Color {
    match p {
        Annotation::Circle { color, .. }
        | Annotation::Rect { color, .. }
        | Annotation::Arrow { color, .. }
        | Annotation::Line { color, .. }
        | Annotation::Highlight { color, .. }
        | Annotation::Text { color, .. }
        | Annotation::Freehand { color, .. } => color.unwrap_or_else(|| p.default_color()),
        _ => p.default_color(),
    }
}

fn annotation_color(p: &Annotation, alpha: f64) -> Rgba {
    let [r, g, b] = primitive_color(p).channels();
    Rgba::new(r, g, b, ((alpha * 255.0) as u8).min(255))
}

/// Paint one annotation onto a monitor surface. The primitive's coordinates
/// are virtual-desktop physical px (§6.4); conversion happens per monitor.
fn paint_primitive(s: &mut Surface, p: &Annotation, m: &MonitorInfo, color: Rgba) {
    let to_px = |x: f64, y: f64| -> (f32, f32) {
        let (lx, ly) = m.to_local(x, y);
        (lx as f32 * m.scale as f32, ly as f32 * m.scale as f32)
    };
    let pen = |p: Option<f64>| ((p.unwrap_or(DEFAULT_STROKE_WIDTH) * m.scale) as f32).max(2.0);
    match p {
        Annotation::Circle { x, y, r, .. } => {
            let (cx, cy) = to_px(*x, *y);
            s.ring(cx, cy, (*r * m.scale) as f32, pen(None), color);
        }
        Annotation::Rect { x, y, w, h, fill, .. } => {
            let (x0, y0) = to_px(*x, *y);
            let (x1, y1) = to_px(x + w, y + h);
            if fill.unwrap_or(false) {
                s.fill_rect(x0, y0, x1, y1, Rgba::new(color.r, color.g, color.b, color.a / 2));
            }
            s.rect_stroke(x0, y0, x1, y1, pen(None), color);
        }
        Annotation::Highlight { x, y, w, h, .. } => {
            let (x0, y0) = to_px(*x, *y);
            let (x1, y1) = to_px(x + w, y + h);
            s.fill_rect(x0, y0, x1, y1, Rgba::new(color.r, color.g, color.b, color.a / 3));
            s.rect_stroke(x0, y0, x1, y1, pen(None), color);
        }
        Annotation::Arrow { from, to, .. } | Annotation::Line { from, to, .. } => {
            let (ax, ay) = to_px(from[0], from[1]);
            let (bx, by) = to_px(to[0], to[1]);
            s.stroke_segment(ax, ay, bx, by, pen(None), color);
            if matches!(p, Annotation::Arrow { .. }) {
                let ang = (by - ay).atan2(bx - ax);
                for off in [-2.4f32, 2.4] {
                    let tip = ang + off * 0.5;
                    s.stroke_segment(bx, by, bx - tip.cos() * 14.0, by - tip.sin() * 14.0, pen(None), color);
                }
            }
        }
        Annotation::Freehand { points, .. } => {
            let pts: Vec<(f32, f32)> = points.iter().map(|pt| to_px(pt[0], pt[1])).collect();
            s.stroke_path(&pts, pen(None), color);
        }
        Annotation::Laser { x, y } => {
            let (cx, cy) = to_px(*x, *y);
            s.fill_circle(cx, cy, 6.0 * m.scale as f32, color);
        }
        Annotation::Text { x, y, .. } => {
            // Text needs a font engine; the honest marker is the anchor dot
            // until a follow-up ships glyph rendering.
            let (cx, cy) = to_px(*x, *y);
            s.fill_circle(cx, cy, 4.0, color);
        }
        _ => {}
    }
}
